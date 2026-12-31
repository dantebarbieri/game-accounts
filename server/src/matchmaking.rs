use crate::{
    AppState,
    error::{ApiError, ApiResult},
    queue::{Entry, Partition, Request, RequestState, compatible},
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub fn create_event(r: &Request) -> Value {
    json!({"request_id":r.id,"pool":r.partition.pool,"variant":r.partition.variant,"rated":r.partition.rated,
        "rules_version":r.partition.rules_version,"seats":r.entries.iter().enumerate().map(|(i,e)|json!({"seat":i,"account_id":e.account})).collect::<Vec<_>>(),
        "join_deadline":r.join_deadline,"start":"on_join","time_control":{"realtime":{"turn_secs":60}}})
}
/// The portal's queue. Its matches meet at a party link (docs/party-links.md)
/// instead of a reserved room, so friends can still join them.
const PARTY_POOL: &str = "party";
pub fn party_partition(game: &str) -> Option<Partition> {
    ["stratego", "skyjo", "fivecrowns", "flip7", "rage", "sorry"]
        .contains(&game)
        .then(|| Partition {
            game: game.into(),
            variant: String::new(),
            pool: PARTY_POOL.into(),
            rated: false,
            rules_version: String::new(),
        })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Casual {
    pub game: String,
}
pub async fn enqueue_casual(
    state: State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Casual>,
) -> ApiResult<Json<Value>> {
    let partition = party_partition(&body.game).ok_or_else(|| ApiError::bad("invalid_queue"))?;
    join_queue(state, headers, partition).await
}
pub async fn enqueue(
    state: State<AppState>,
    headers: HeaderMap,
    Json(partition): Json<Partition>,
) -> ApiResult<Json<Value>> {
    let allowed = match partition.game.as_str() {
        "stratego" => [
            "stratego:1v1",
            "fieldtactics:1v1",
            "stratego:casual",
            "fieldtactics:casual",
        ]
        .contains(&partition.pool.as_str()),
        "skyjo" => ["skyjo:ffa", "skyjo:casual"].contains(&partition.pool.as_str()),
        "fivecrowns" => [
            "fivecrowns:ffa",
            "fivecrowns:casual",
            "fivecrowns:janet-ffa",
            "fivecrowns:janet-casual",
        ]
        .contains(&partition.pool.as_str()),
        "flip7" => ["flip7:ffa", "flip7:casual"].contains(&partition.pool.as_str()),
        "rage" => ["rage:ffa", "rage:casual"].contains(&partition.pool.as_str()),
        "sorry" => {
            ["sorry:ffa4-playout", "sorry:casual-playout"].contains(&partition.pool.as_str())
        }
        _ => false,
    };
    if !allowed
        || partition.rated
            != matches!(
                partition.pool.as_str(),
                "stratego:1v1"
                    | "fieldtactics:1v1"
                    | "skyjo:ffa"
                    | "fivecrowns:ffa"
                    | "fivecrowns:janet-ffa"
                    | "flip7:ffa"
                    | "rage:ffa"
                    | "sorry:ffa4-playout"
            )
    {
        return Err(ApiError::bad("invalid_queue"));
    }
    join_queue(state, headers, partition).await
}
async fn join_queue(
    State(state): State<AppState>,
    headers: HeaderMap,
    partition: Partition,
) -> ApiResult<Json<Value>> {
    let account = crate::social::actor(&state, &headers).await?;
    crate::social::human(&state, account).await?;
    let row=sqlx::query("SELECT kind,EXISTS(SELECT 1 FROM sanctions WHERE account_id=$1 AND kind IN ('queue_ban','suspend') AND lifted_at IS NULL AND (until IS NULL OR until>now())) AS banned FROM accounts WHERE id=$1")
        .bind(account).fetch_one(&state.db).await?;
    if row.get::<bool, _>("banned") || (partition.rated && row.get::<String, _>("kind") != "full") {
        return Err(ApiError::forbidden());
    }
    let playing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM matches m JOIN match_players p ON p.match_id=m.id WHERE p.account_id=$1 AND m.status='open' AND m.source='queue')")
        .bind(account).fetch_one(&state.db).await?;
    if playing {
        return Err(ApiError::conflict("already_playing"));
    }
    let accepting: bool = sqlx::query_scalar("SELECT accepting_new FROM games WHERE id=$1")
        .bind(&partition.game)
        .fetch_optional(&state.db)
        .await?
        .unwrap_or(false);
    if !accepting {
        return Err(ApiError::conflict("game_draining"));
    }
    let rating = sqlx::query("SELECT algo,r,rd FROM ratings WHERE account_id=$1 AND pool=$2")
        .bind(account)
        .bind(&partition.pool)
        .fetch_optional(&state.db)
        .await?;
    let (rating, deviation) = rating
        .map(|r| {
            if r.get::<String, _>("algo") == "weng_lin" {
                (
                    1500. + 40. * (r.get::<f64, _>("r") - 25.),
                    40. * r.get::<f64, _>("rd"),
                )
            } else {
                (r.get("r"), r.get("rd"))
            }
        })
        .unwrap_or((1500., 350.));
    let now = Utc::now();
    state.queue.lock().await.enqueue(
        Entry {
            account,
            partition,
            rating,
            deviation,
            joined: now,
            connected: now,
        },
        now,
    )?;
    Ok(Json(json!({"state":"queued"})))
}
pub async fn leave(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = crate::social::actor(&state, &headers).await?;
    let mut q = state.queue.lock().await;
    q.entries.remove(&id);
    let request = q
        .requests
        .values()
        .find(|r| r.entries.iter().any(|e| e.account == id))
        .map(|r| r.id);
    if let Some(request) = request {
        q.cancel(request, Some(id), Utc::now());
    }
    Ok(Json(json!({"state":"none"})))
}
pub async fn current(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = crate::social::actor(&state, &headers).await?;
    let mut q = state.queue.lock().await;
    if let Some(e) = q.entries.get_mut(&id) {
        // The portal polls this instead of holding an event stream open.
        e.connected = Utc::now();
        return Ok(Json(
            json!({"state":"queued","partition":e.partition,"joined":e.joined}),
        ));
    }
    if let Some(r) = q
        .requests
        .values()
        .find(|r| r.entries.iter().any(|e| e.account == id))
    {
        let mut v = serde_json::to_value(&r.state).map_err(|_| ApiError::bad("invalid_state"))?;
        v["request_id"] = json!(r.id);
        v["join_deadline"] = json!(r.join_deadline);
        if let RequestState::Assigned { room_code } | RequestState::Started { room_code } = &r.state
        {
            let game = state
                .config
                .games
                .iter()
                .find(|g| g.id == r.partition.game)
                .ok_or_else(ApiError::not_found)?;
            v["url"] = json!(crate::social::invite_url(&game.id, &game.url, room_code));
            if matches!(r.state, RequestState::Started { .. }) {
                v["state"] = json!("playing");
            }
        }
        return Ok(Json(v));
    }
    drop(q);
    let playing=sqlx::query("SELECT g.origin,m.room_code FROM matches m JOIN match_players p ON p.match_id=m.id JOIN games g ON g.id=m.game_id WHERE p.account_id=$1 AND m.status='open' AND m.source='queue' LIMIT 1").bind(id).fetch_optional(&state.db).await?;
    if let Some(r) = playing {
        return Ok(Json(
            json!({"state":"playing","url":format!("{}/rooms/{}",r.get::<String,_>("origin"),r.get::<String,_>("room_code"))}),
        ));
    }
    Ok(Json(json!({"state":"none"})))
}
pub async fn accept(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let account = crate::social::actor(&state, &headers).await?;
    let mut q = state.queue.lock().await;
    let game = &q
        .requests
        .get(&id)
        .ok_or_else(ApiError::not_found)?
        .partition
        .game;
    let mut tx = state.db.begin().await?;
    let accepting: bool =
        sqlx::query_scalar("SELECT accepting_new FROM games WHERE id=$1 FOR SHARE")
            .bind(game)
            .fetch_one(&mut *tx)
            .await?;
    if !accepting {
        return Err(ApiError::conflict("game_draining"));
    }
    let now = Utc::now();
    let ready = q.accept(id, account, now)?;
    let r = q.requests.get_mut(&id).ok_or_else(ApiError::not_found)?;
    if ready && r.partition.pool == PARTY_POOL {
        r.state = RequestState::Assigned {
            room_code: id.to_string(),
        };
        // Long enough for every portal page to ask where to go.
        r.join_deadline = now + chrono::Duration::seconds(15);
    } else if ready {
        sqlx::query("INSERT INTO events(game_id,kind,payload) VALUES($1,'CreateRoom',$2)")
            .bind(&r.partition.game)
            .bind(create_event(r))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
pub struct Ack {
    pub state: String,
    pub room_code: Option<String>,
    pub reason: Option<String>,
}
pub async fn ack(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Ack>,
) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    let mut q = state.queue.lock().await;
    let r = q.requests.get(&id).ok_or_else(ApiError::not_found)?;
    if r.partition.game != game {
        return Err(ApiError::not_found());
    }
    match body.state.as_str() {
        "created" => {
            let room = body
                .room_code
                .ok_or_else(|| ApiError::bad("missing_room"))?;
            if room.is_empty()
                || room.len() > 32
                || !room.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(ApiError::bad("invalid_room"));
            }
            q.created(id, &game, &room, Utc::now())?;
            let r = &q.requests[&id];
            let url = &state
                .config
                .games
                .iter()
                .find(|g| g.id == game)
                .ok_or_else(ApiError::not_found)?
                .url;
            for entry in &r.entries {
                sqlx::query(
                    "INSERT INTO events(account_id,kind,payload) VALUES($1,'match_found',$2)",
                )
                .bind(entry.account)
                .bind(json!({"request_id":id,"room_code":room,"url":format!("{url}/rooms/{room}")}))
                .execute(&state.db)
                .await?;
            }
        }
        "failed" => {
            tracing::warn!(%id,reason=?body.reason,"game room creation failed");
            q.cancel(id, None, Utc::now());
        }
        _ => return Err(ApiError::bad("invalid_ack")),
    }
    Ok(Json(json!({"ok":true})))
}

pub async fn tick(state: &AppState) -> ApiResult<()> {
    let mut q = state.queue.lock().await;
    let now = Utc::now();
    let requests = q.requests.clone();
    let expired = q.expire(now);
    for id in expired {
        let request = requests.get(&id).expect("expired request was present");
        if request.partition.pool == PARTY_POOL {
            continue;
        }
        sqlx::query("INSERT INTO events(game_id,kind,payload) VALUES($1,'CancelRoom',$2)")
            .bind(&request.partition.game)
            .bind(json!({"request_id":id}))
            .execute(&state.db)
            .await?;
        for entry in &request.entries {
            sqlx::query(
                "INSERT INTO events(account_id,kind,payload) VALUES($1,'match_expired',$2)",
            )
            .bind(entry.account)
            .bind(json!({"request_id":id}))
            .execute(&state.db)
            .await?;
        }
    }
    let mut entries = q.entries.values().cloned().collect::<Vec<_>>();
    let accepting: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT id FROM games WHERE accepting_new")
            .fetch_all(&state.db)
            .await?
            .into_iter()
            .collect();
    entries.retain(|entry| accepting.contains(&entry.partition.game));
    entries.sort_by_key(|e| e.joined);
    let mut used = std::collections::BTreeSet::new();
    for entry in &entries {
        if used.contains(&entry.account) {
            continue;
        }
        let target = if entry.partition.game == "sorry" {
            4
        } else if ["skyjo", "fivecrowns", "flip7", "rage"].contains(&entry.partition.game.as_str())
        {
            let mut wait = (now - entry.joined).num_seconds();
            // Settle for fewer players sooner: friends can still join a party.
            if entry.partition.pool == PARTY_POOL {
                wait *= 3;
            }
            if wait >= 60 {
                2
            } else if wait >= 30 {
                3
            } else {
                4
            }
        } else {
            2
        };
        let mut group = vec![entry.clone()];
        for candidate in &entries {
            if candidate.account == entry.account
                || used.contains(&candidate.account)
                || group.iter().any(|e| e.account == candidate.account)
            {
                continue;
            }
            if !group.iter().all(|e| compatible(e, candidate, now)) {
                continue;
            }
            let mut denied = false;
            for member in &group {
                let block:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM blocks WHERE (blocker=$1 AND blocked=$2) OR (blocker=$2 AND blocked=$1))").bind(member.account).bind(candidate.account).fetch_one(&state.db).await?;
                if block {
                    denied = true;
                    break;
                }
            }
            if denied {
                continue;
            }
            group.push(candidate.clone());
            if group.len() == target {
                break;
            }
        }
        if group.len() == target {
            let ids = group.iter().map(|e| e.account).collect::<Vec<_>>();
            let request = q.propose(&ids, now)?;
            for account in ids {
                used.insert(account);
                sqlx::query(
                    "INSERT INTO events(account_id,kind,payload) VALUES($1,'match_proposed',$2)",
                )
                .bind(account)
                .bind(json!({"request_id":request,"expires_at":now+chrono::Duration::seconds(20)}))
                .execute(&state.db)
                .await?;
            }
        }
    }
    Ok(())
}
