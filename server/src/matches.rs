use crate::{
    AppState,
    error::{ApiError, ApiResult},
    queue::{Partition, RequestState},
};
use axum::{
    Json,
    extract::{Path, State},
    http::HeaderMap,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Seat {
    pub seat: i32,
    pub account_id: Uuid,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenMatch {
    pub pool: String,
    pub rules_version: String,
    pub source: String,
    pub request_id: Option<Uuid>,
    pub room_code: String,
    pub seats: Vec<Seat>,
    #[serde(default)]
    pub rated: bool,
    #[serde(default)]
    pub variant: String,
    #[serde(default = "realtime")]
    pub time_control: Value,
}
fn realtime() -> Value {
    json!({"realtime":{"turn_secs":60}})
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Outcome {
    pub seat: i32,
    pub kind: String,
    pub place: Option<i32>,
    pub at: DateTime<Utc>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Placement {
    pub seat: i32,
    pub place: i32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResultPayload {
    pub placements: Vec<Placement>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: u64,
    pub moves: u64,
    #[serde(default)]
    pub extra: Value,
}

pub fn canonical_hash(value: &Value) -> Vec<u8> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut entries = object.iter().collect::<Vec<_>>();
                entries.sort_by_key(|(key, _)| *key);
                Value::Object(
                    entries
                        .into_iter()
                        .map(|(key, value)| (key.clone(), sorted(value)))
                        .collect(),
                )
            }
            Value::Array(values) => Value::Array(values.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    Sha256::digest(serde_json::to_vec(&sorted(value)).expect("JSON value serializes")).to_vec()
}

pub async fn game(state: &AppState, headers: &HeaderMap) -> ApiResult<String> {
    let credential = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or_else(ApiError::unauthorized)?;
    let hash = Sha256::digest(credential.as_bytes()).to_vec();
    sqlx::query_scalar("SELECT id FROM games WHERE credential_hash=$1")
        .bind(hash)
        .fetch_optional(&state.db)
        .await?
        .ok_or_else(ApiError::unauthorized)
}

fn pool_game(pool: &str, game: &str) -> bool {
    match pool {
        "stratego:1v1" | "fieldtactics:1v1" | "stratego:casual" | "fieldtactics:casual" => {
            game == "stratego"
        }
        "pandemic:coop" => game == "pandemic",
        "skyjo:ffa" | "skyjo:casual" => game == "skyjo",
        "sorry:ffa4-playout" | "sorry:casual-playout" => game == "sorry",
        _ => false,
    }
}

pub async fn open(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<OpenMatch>,
) -> ApiResult<Json<Value>> {
    let game_id = game(&state, &headers).await?;
    if !pool_game(&body.pool, &game_id)
        || body.seats.len() < 2
        || body.seats.len() > 8
        || (game_id == "stratego" && body.seats.len() != 2)
        || (game_id == "sorry" && body.seats.len() != 4)
        || (game_id == "pandemic" && body.seats.len() > 6)
        || body.rules_version.len() > 100
        || body.room_code.is_empty()
        || body.room_code.len() > 32
        || ![
            "queue",
            "room",
            "seek",
            "challenge",
            "backfill",
            "rated_bots",
        ]
        .contains(&body.source.as_str())
        || body.seats.iter().any(|s| s.seat < 0)
        || body
            .seats
            .iter()
            .map(|s| s.seat)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != body.seats.len()
    {
        return Err(ApiError::bad("invalid_match"));
    }
    let payload = serde_json::to_value(&body).map_err(|_| ApiError::bad("invalid_match"))?;
    let mut queue = state.queue.lock().await;
    let mut tx = state.db.begin().await?;
    // Serializes concurrent first opens without relying on a check-then-insert.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("{game_id}:{local}"))
        .execute(&mut *tx)
        .await?;
    if let Some(row) = sqlx::query(
        "SELECT open_payload,open_eligibility FROM matches WHERE game_id=$1 AND local_ref=$2",
    )
    .bind(&game_id)
    .bind(local)
    .fetch_optional(&mut *tx)
    .await?
    {
        if row.get::<Value, _>("open_payload") != payload {
            return Err(ApiError::conflict("open_conflict"));
        }
        return Ok(Json(row.get("open_eligibility")));
    }
    if body.source == "queue" {
        let id = body
            .request_id
            .ok_or_else(|| ApiError::conflict("request_not_assigned"))?;
        queue.check_open(
            id,
            &Partition {
                game: game_id.clone(),
                variant: body.variant.clone(),
                pool: body.pool.clone(),
                rated: body.rated,
                rules_version: body.rules_version.clone(),
            },
            &body.seats.iter().map(|s| s.account_id).collect::<Vec<_>>(),
            &body.room_code,
            Utc::now(),
        )?;
    } else if body.request_id.is_some() {
        // Correspondence is a later rollout phase; never accept an unissued capability.
        return Err(ApiError::conflict("unknown_request"));
    }
    let mut humans = 0usize;
    let mut bots = 0usize;
    let mut full = true;
    let mut accounts = Vec::new();
    let mut human_ids = std::collections::BTreeSet::new();
    for seat in &body.seats {
        let row = sqlx::query("SELECT kind,status FROM accounts WHERE id=$1")
            .bind(seat.account_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::bad("unknown_account"))?;
        let kind: String = row.get("kind");
        let status: String = row.get("status");
        let bot = kind == "bot";
        if bot {
            let belongs: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE account_id=$1 AND game_id=$2)",
            )
            .bind(seat.account_id)
            .bind(&game_id)
            .fetch_one(&mut *tx)
            .await?;
            if !belongs {
                return Err(ApiError::bad("wrong_game_bot"));
            }
            bots += 1;
        } else {
            if !human_ids.insert(seat.account_id) {
                return Err(ApiError::bad("duplicate_human_seat"));
            }
            humans += 1;
            full &= kind == "full" && status == "active";
        }
        accounts.push((seat, bot));
    }
    if body.source == "queue" {
        let ids = body.seats.iter().map(|s| s.account_id).collect::<Vec<_>>();
        let forbidden:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id=ANY($1) AND status<>'active') OR EXISTS(SELECT 1 FROM sanctions WHERE account_id=ANY($1) AND kind IN ('suspend','queue_ban') AND lifted_at IS NULL AND (until IS NULL OR until>now())) OR EXISTS(SELECT 1 FROM blocks WHERE blocker=ANY($1) AND blocked=ANY($1))")
            .bind(&ids).fetch_one(&mut *tx).await?;
        if forbidden || bots > 0 || (body.rated && !full) {
            return Err(ApiError::conflict("request_not_assigned"));
        }
    }
    let source_ok = (body.source == "queue" && bots == 0 && (game_id != "sorry" || humans == 4))
        || (body.source == "rated_bots" && humans == 1 && bots > 0)
        || (game_id == "pandemic" && body.source == "room" && body.rated && humans > 0);
    let eligible = body.rated && full && source_ok && !body.pool.contains("casual");
    let reasons = if eligible {
        vec![]
    } else {
        vec!["open_ineligible"]
    };
    let eligibility = json!({"rated_at_open":eligible,"eligible":eligible,"reasons":reasons});
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO matches(id,game_id,local_ref,pool,rules_version,source,request_id,time_control,open_payload,open_eligibility,room_code) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(id).bind(&game_id).bind(local).bind(&body.pool).bind(&body.rules_version).bind(&body.source)
        .bind(body.request_id).bind(&body.time_control).bind(payload).bind(&eligibility).bind(&body.room_code).execute(&mut *tx).await?;
    for (seat, bot) in accounts {
        sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) VALUES($1,$2,$3,$4,$5)")
            .bind(id).bind(seat.seat).bind(seat.account_id).bind(bot).bind(eligible&&!bot).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    if body.source == "queue"
        && let Some(r) = body.request_id.and_then(|id| queue.requests.get_mut(&id))
    {
        r.state = RequestState::Started {
            room_code: body.room_code.clone(),
        };
    }
    Ok(Json(eligibility))
}

pub async fn outcome(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<Outcome>,
) -> ApiResult<Json<Value>> {
    let game_id = game(&state, &headers).await?;
    if !["finished", "resign", "disconnect", "timeout"].contains(&body.kind.as_str())
        || (body.kind == "finished") != body.place.is_some()
        || body.place.is_some_and(|p| p < 1)
    {
        return Err(ApiError::bad("invalid_outcome"));
    }
    let mut tx = state.db.begin().await?;
    let row = sqlx::query(
        "SELECT id,status,pool FROM matches WHERE game_id=$1 AND local_ref=$2 FOR UPDATE",
    )
    .bind(&game_id)
    .bind(local)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let id: Uuid = row.get("id");
    if let Some(existing) = sqlx::query(
        "SELECT seat,kind,locked_place,at FROM match_seat_outcomes WHERE match_id=$1 AND seat=$2",
    )
    .bind(id)
    .bind(body.seat)
    .fetch_optional(&mut *tx)
    .await?
    {
        let old = Outcome {
            seat: existing.get("seat"),
            kind: existing.get("kind"),
            place: existing.get("locked_place"),
            at: existing.get("at"),
        };
        return if old == body {
            Ok(Json(json!({"ok":true})))
        } else {
            Err(ApiError::conflict("outcome_conflict"))
        };
    }
    if row.get::<String, _>("status") != "open" {
        return Err(ApiError::conflict("match_not_open"));
    }
    let pool: String = row.get("pool");
    if pool == "pandemic:coop" || (body.kind == "finished" && pool != "sorry:ffa4-playout") {
        return Err(ApiError::bad("outcome_not_supported"));
    }
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM match_players WHERE match_id=$1 AND seat=$2)",
    )
    .bind(id)
    .bind(body.seat)
    .fetch_one(&mut *tx)
    .await?;
    if !valid {
        return Err(ApiError::bad("unknown_seat"));
    }
    if let Some(place) = body.place {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM match_players WHERE match_id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        let taken:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM match_seat_outcomes WHERE match_id=$1 AND locked_place=$2)").bind(id).bind(place).fetch_one(&mut *tx).await?;
        if i64::from(place) > count || taken {
            return Err(ApiError::bad("invalid_locked_place"));
        }
    }
    sqlx::query("INSERT INTO match_seat_outcomes(match_id,seat,kind,locked_place,at) VALUES($1,$2,$3,$4,$5)")
        .bind(id).bind(body.seat).bind(body.kind).bind(body.place).bind(body.at).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}

pub fn validate_placements(
    seats: &[i32],
    outcomes: &[Outcome],
    placements: &[Placement],
) -> ApiResult<()> {
    let map = placements
        .iter()
        .map(|p| (p.seat, p.place))
        .collect::<std::collections::BTreeMap<_, _>>();
    if map.len() != seats.len()
        || placements.len() != seats.len()
        || seats.iter().any(|s| !map.contains_key(s))
        || placements
            .iter()
            .any(|p| p.place < 1 || p.place > seats.len() as i32)
    {
        return Err(ApiError::bad("invalid_placements"));
    }
    let forfeits = outcomes
        .iter()
        .filter(|o| o.kind != "finished")
        .collect::<Vec<_>>();
    for o in outcomes {
        if let Some(place) = o.place
            && map[&o.seat] != place
        {
            return Err(ApiError::bad("locked_place_mismatch"));
        }
    }
    for f in &forfeits {
        for seat in seats {
            if !forfeits.iter().any(|o| o.seat == *seat) && map[&f.seat] <= map[seat] {
                return Err(ApiError::bad("forfeiter_above_finisher"));
            }
        }
        for other in &forfeits {
            if f.at < other.at && map[&f.seat] <= map[&other.seat] {
                return Err(ApiError::bad("forfeit_order"));
            }
        }
    }
    Ok(())
}

pub fn synthesize(seats: &[i32], outcomes: &[Outcome]) -> Vec<Placement> {
    let locked = outcomes
        .iter()
        .filter(|o| o.kind == "finished")
        .collect::<Vec<_>>();
    let mut forfeits = outcomes
        .iter()
        .filter(|o| o.kind != "finished")
        .collect::<Vec<_>>();
    forfeits.sort_by_key(|o| (o.at, o.seat));
    let next = locked.iter().filter_map(|o| o.place).max().unwrap_or(0) + 1;
    seats
        .iter()
        .map(|seat| {
            let place = if let Some(o) = locked.iter().find(|o| o.seat == *seat) {
                o.place.expect("locked placement")
            } else if let Some(pos) = forfeits.iter().position(|o| o.seat == *seat) {
                seats.len() as i32 - pos as i32
            } else {
                next
            };
            Placement { seat: *seat, place }
        })
        .collect()
}

pub async fn result(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let game_id = game(&state, &headers).await?;
    let payload = body.get("payload").cloned().unwrap_or(body);
    let response = finalize(&state, &game_id, local, payload, false).await?;
    Ok(Json(response))
}

async fn outcomes(conn: &mut PgConnection, id: Uuid) -> ApiResult<Vec<Outcome>> {
    Ok(
        sqlx::query("SELECT seat,kind,locked_place,at FROM match_seat_outcomes WHERE match_id=$1")
            .bind(id)
            .fetch_all(conn)
            .await?
            .into_iter()
            .map(|r| Outcome {
                seat: r.get("seat"),
                kind: r.get("kind"),
                place: r.get("locked_place"),
                at: r.get("at"),
            })
            .collect(),
    )
}

pub async fn finalize(
    state: &AppState,
    game_id: &str,
    local: Uuid,
    payload: Value,
    synthesized: bool,
) -> ApiResult<Value> {
    let parsed: ResultPayload =
        serde_json::from_value(payload.clone()).map_err(|_| ApiError::bad("invalid_result"))?;
    let pool: String =
        sqlx::query_scalar("SELECT pool FROM matches WHERE game_id=$1 AND local_ref=$2")
            .bind(game_id)
            .bind(local)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(ApiError::not_found)?;
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,1))")
        .bind(&pool)
        .execute(&mut *tx)
        .await?;
    let row=sqlx::query("SELECT id,status,open_eligibility,source FROM matches WHERE game_id=$1 AND local_ref=$2 FOR UPDATE")
        .bind(game_id).bind(local).fetch_optional(&mut *tx).await?.ok_or_else(ApiError::not_found)?;
    let id: Uuid = row.get("id");
    let hash = canonical_hash(&payload);
    if let Some(old) =
        sqlx::query("SELECT payload_sha256,rated,eligibility FROM match_results WHERE match_id=$1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
    {
        if old.get::<Vec<u8>, _>("payload_sha256") != hash {
            return Err(ApiError::conflict("result_conflict"));
        }
        return Ok(
            json!({"ok":true,"rated":old.get::<bool,_>("rated"),"eligibility":old.get::<Value,_>("eligibility")}),
        );
    }
    if row.get::<String, _>("status") != "open" {
        return Err(ApiError::conflict("match_void"));
    }
    let players=sqlx::query("SELECT seat,account_id,bot_at_open,rated FROM match_players WHERE match_id=$1 ORDER BY seat").bind(id).fetch_all(&mut *tx).await?;
    let seats = players
        .iter()
        .map(|r| r.get::<i32, _>("seat"))
        .collect::<Vec<_>>();
    let outcomes = outcomes(&mut tx, id).await?;
    validate_placements(&seats, &outcomes, &parsed.placements)?;
    if pool != "pandemic:coop" {
        let mut ranked = parsed
            .placements
            .iter()
            .map(|p| p.place)
            .collect::<Vec<_>>();
        ranked.sort_unstable();
        if pool == "sorry:ffa4-playout" && !synthesized && ranked.windows(2).any(|p| p[0] == p[1]) {
            return Err(ApiError::bad("playout_requires_full_order"));
        }
        for (index, place) in ranked.iter().enumerate() {
            if (index == 0 || ranked[index - 1] != *place) && *place != index as i32 + 1 {
                return Err(ApiError::bad("invalid_rank_sequence"));
            }
        }
    }
    let has_forfeit = outcomes.iter().any(|o| o.kind != "finished");
    let limits = sqlx::query("SELECT min_duration_secs,min_moves FROM games WHERE id=$1")
        .bind(game_id)
        .fetch_one(&mut *tx)
        .await?;
    let mut reasons = Vec::new();
    if !row.get::<Value, _>("open_eligibility")["eligible"]
        .as_bool()
        .unwrap_or(false)
    {
        reasons.push("open_ineligible");
    }
    for player in players.iter().filter(|r| r.get::<bool, _>("bot_at_open")) {
        let calibrated:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ratings WHERE account_id=$1 AND pool=$2 AND fixed AND calibration_id IS NOT NULL)")
            .bind(player.get::<Uuid,_>("account_id")).bind(&pool).fetch_one(&mut *tx).await?;
        if !calibrated && !reasons.contains(&"missing_calibration") {
            reasons.push("missing_calibration");
        }
    }
    if pool == "pandemic:coop" {
        let difficulty = parsed
            .extra
            .get("difficulty")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::bad("missing_difficulty"))?;
        if parsed.extra.get("won").and_then(Value::as_bool).is_none() {
            return Err(ApiError::bad("missing_team_outcome"));
        }
        let calibrated:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pandemic_opponents WHERE pool=$1 AND difficulty=$2 AND players=$3 AND calibration_id IS NOT NULL)")
            .bind(&pool).bind(difficulty).bind(players.len() as i32).fetch_one(&mut *tx).await?;
        if !calibrated && !reasons.contains(&"missing_calibration") {
            reasons.push("missing_calibration");
        }
    }
    if !has_forfeit
        && (parsed.duration_secs < limits.get::<i32, _>("min_duration_secs") as u64
            || parsed.moves < limits.get::<i32, _>("min_moves") as u64)
    {
        reasons.push("too_short");
    }
    let humans = players
        .iter()
        .filter(|r| !r.get::<bool, _>("bot_at_open"))
        .map(|r| r.get::<Uuid, _>("account_id"))
        .collect::<Vec<_>>();
    let versus_bots = row.get::<String, _>("source") == "rated_bots";
    if versus_bots {
        let count:i64=sqlx::query_scalar("SELECT count(*) FROM match_results r JOIN matches m ON m.id=r.match_id JOIN match_players p ON p.match_id=m.id WHERE p.account_id=ANY($1) AND m.pool=$2 AND m.status='finished' AND m.source='rated_bots' AND r.rated AND r.received_at>=date_trunc('day',now())")
            .bind(&humans).bind(&pool).fetch_one(&mut *tx).await?;
        if count >= 10 {
            reasons.push("bot_cap");
        }
    } else if pool != "pandemic:coop" {
        for (i, a) in humans.iter().enumerate() {
            for b in humans.iter().skip(i + 1) {
                let count:i64=sqlx::query_scalar("SELECT count(*) FROM match_results r JOIN matches m ON m.id=r.match_id WHERE m.pool=$1 AND m.status='finished' AND r.rated AND r.received_at>=date_trunc('day',now()) AND EXISTS(SELECT 1 FROM match_players p WHERE p.match_id=m.id AND p.account_id=$2) AND EXISTS(SELECT 1 FROM match_players p WHERE p.match_id=m.id AND p.account_id=$3)")
                .bind(&pool).bind(a).bind(b).fetch_one(&mut *tx).await?;
                if count >= 3 && !reasons.contains(&"pair_cap") {
                    reasons.push("pair_cap");
                }
            }
        }
    }
    let rated = reasons.is_empty();
    let eligibility = json!({"eligible":rated,"reasons":reasons});
    sqlx::query("INSERT INTO match_results(match_id,payload,payload_sha256,synthesized,rated,eligibility) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(id).bind(&payload).bind(hash).bind(synthesized).bind(rated).bind(&eligibility).execute(&mut *tx).await?;
    if rated {
        crate::rating_store::apply(&mut tx, id, &pool, &parsed, None).await?;
    }
    sqlx::query("UPDATE matches SET status='finished' WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let mut counted = std::collections::BTreeSet::new();
    for player in &players {
        let account: Uuid = player.get("account_id");
        if !counted.insert(account) {
            continue;
        }
        let seat: i32 = player.get("seat");
        let placement = parsed
            .placements
            .iter()
            .find(|p| p.seat == seat)
            .expect("validated seat");
        let tied_first = parsed.placements.iter().filter(|p| p.place == 1).count() > 1;
        let won = if pool == "pandemic:coop" {
            parsed.extra["won"]
                .as_bool()
                .expect("validated team outcome")
        } else {
            placement.place == 1 && !tied_first
        };
        let draw = pool != "pandemic:coop" && placement.place == 1 && tied_first;
        sqlx::query("INSERT INTO game_stats(account_id,game_id,key,value) VALUES($1,$2,'summary',jsonb_build_object('games',1,'wins',$3::bigint,'draws',$4::bigint)) ON CONFLICT(account_id,game_id,key) DO UPDATE SET value=jsonb_build_object('games',(game_stats.value->>'games')::bigint+1,'wins',(game_stats.value->>'wins')::bigint+$3,'draws',(game_stats.value->>'draws')::bigint+$4)")
            .bind(account).bind(game_id).bind(i64::from(won)).bind(i64::from(draw)).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO audit_log(action,target,data) VALUES('match_result',$1,$2)")
        .bind(id.to_string())
        .bind(json!({"rated":rated}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let request_id: Option<Uuid> = sqlx::query_scalar("SELECT request_id FROM matches WHERE id=$1")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if let Some(id) = request_id {
        state.queue.lock().await.requests.remove(&id);
    }
    Ok(json!({"ok":true,"rated":rated,"eligibility":eligibility}))
}

#[derive(Deserialize)]
pub struct Abandon {
    reason: String,
}
pub async fn abandon(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<Abandon>,
) -> ApiResult<Json<Value>> {
    let game_id = game(&state, &headers).await?;
    if !["unrecoverable", "no_contest"].contains(&body.reason.as_str()) {
        return Err(ApiError::bad("invalid_reason"));
    }
    let mut tx = state.db.begin().await?;
    let row =
        sqlx::query("SELECT id,status FROM matches WHERE game_id=$1 AND local_ref=$2 FOR UPDATE")
            .bind(&game_id)
            .bind(local)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(row) = row else {
        return Ok(Json(json!({"unknown":true})));
    };
    let id: Uuid = row.get("id");
    let status: String = row.get("status");
    if status != "open" {
        return Ok(Json(json!({"status":status})));
    }
    let os = outcomes(&mut tx, id).await?;
    if os.iter().any(|o| o.kind != "finished") {
        let seats =
            sqlx::query_scalar("SELECT seat FROM match_players WHERE match_id=$1 ORDER BY seat")
                .bind(id)
                .fetch_all(&mut *tx)
                .await?;
        let payload = serde_json::to_value(ResultPayload {
            placements: synthesize(&seats, &os),
            ended_at: os.iter().map(|o| o.at).max().unwrap_or_else(Utc::now),
            duration_secs: 0,
            moves: 0,
            extra: json!({"abandon":body.reason}),
        })
        .map_err(|_| ApiError::bad("synthesis_failed"))?;
        tx.commit().await?;
        return Ok(Json(
            finalize(&state, &game_id, local, payload, true).await?,
        ));
    }
    sqlx::query("UPDATE matches SET status='void',void_reason=$2 WHERE id=$1")
        .bind(id)
        .bind(body.reason)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let request_id: Option<Uuid> = sqlx::query_scalar("SELECT request_id FROM matches WHERE id=$1")
        .bind(id)
        .fetch_one(&state.db)
        .await?;
    if let Some(id) = request_id {
        state.queue.lock().await.requests.remove(&id);
    }
    Ok(Json(json!({"status":"void"})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sorry_locked_schedule() {
        let t = Utc::now();
        let os = vec![
            Outcome {
                seat: 0,
                kind: "finished".into(),
                place: Some(1),
                at: t,
            },
            Outcome {
                seat: 1,
                kind: "finished".into(),
                place: Some(2),
                at: t,
            },
            Outcome {
                seat: 2,
                kind: "disconnect".into(),
                place: None,
                at: t,
            },
        ];
        let p = synthesize(&[0, 1, 2, 3], &os);
        assert_eq!(
            p.iter().map(|p| p.place).collect::<Vec<_>>(),
            vec![1, 2, 4, 3]
        );
        validate_placements(&[0, 1, 2, 3], &os, &p).unwrap();
    }
    #[test]
    fn canonical_nested_keys() {
        assert_eq!(
            canonical_hash(&json!({"b":{"d":1,"c":2},"a":3})),
            canonical_hash(&serde_json::from_str::<Value>(r#"{"a":3,"b":{"c":2,"d":1}}"#).unwrap())
        );
    }
}
