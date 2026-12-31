use crate::{
    AppState,
    error::{ApiError, ApiResult},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, header},
};
use chrono::{Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

pub async fn actor(state: &AppState, headers: &HeaderMap) -> ApiResult<Uuid> {
    let claims = crate::auth::verify_bearer(&state.auth, headers).await?;
    let id = claims.sub;
    Ok(id)
}

/// For what signed-out visitors may also use. A bad token is still an error.
async fn optional_actor(state: &AppState, headers: &HeaderMap) -> ApiResult<Option<Uuid>> {
    if !headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    actor(state, headers).await.map(Some)
}

pub async fn human(state: &AppState, id: Uuid) -> ApiResult<()> {
    let allowed:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id=$1 AND kind IN ('full','guest') AND status='active')")
        .bind(id).fetch_one(&state.db).await?;
    if allowed {
        Ok(())
    } else {
        Err(ApiError::forbidden())
    }
}

pub async fn blocked(conn: &mut sqlx::PgConnection, a: Uuid, b: Uuid) -> ApiResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM blocks WHERE (blocker=$1 AND blocked=$2) OR (blocker=$2 AND blocked=$1))")
        .bind(a).bind(b).fetch_one(conn).await?)
}
async fn lock_pair(conn: &mut sqlx::PgConnection, a: Uuid, b: Uuid) -> ApiResult<()> {
    let (a, b) = if a < b { (a, b) } else { (b, a) };
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,2))")
        .bind(format!("{a}:{b}"))
        .execute(conn)
        .await?;
    Ok(())
}

pub fn valid_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (3..=20).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        && ![
            "admin",
            "administrator",
            "owner",
            "moderator",
            "accounts",
            "deleted",
            "system",
            "support",
            "root",
            "fuck",
            "shit",
            "nigger",
            "nazi",
        ]
        .iter()
        .any(|w| lower.contains(w))
        && !lower.ends_with("bot")
        && !lower.contains("-bot")
        && !lower.starts_with("guest-")
}

pub fn valid_symbol(symbol: &str) -> bool {
    // ISO country codes (flags render client-side) and a deliberately small emoji set.
    const COUNTRIES: &str = "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";
    COUNTRIES.split(' ').any(|c| c == symbol)
        || [
            "😀", "😎", "🐱", "🐶", "🦊", "🐼", "🐸", "🦉", "🌻", "🌈", "⭐", "🎲", "🚀", "🎮",
        ]
        .contains(&symbol)
}

async fn profile_value(state: &AppState, id: Uuid, own: bool) -> ApiResult<Value> {
    let row =
        sqlx::query("SELECT id,kind,name::text,flag,status,created_at FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(ApiError::not_found)?;
    let deleted = row.get::<String, _>("status") == "deleted";
    let ratings=sqlx::query("SELECT r.pool,r.algo,r.r,r.rd,r.vol,r.games,r.last_rated_at,r.fixed,c.run_at AS calibrated_at FROM ratings r LEFT JOIN calibrations c ON c.id=r.calibration_id WHERE r.account_id=$1 ORDER BY r.pool")
        .bind(id).fetch_all(&state.db).await?.iter().map(|r| {
            let algo:String=r.get("algo"); let value:f64=r.get("r"); let mut rd:f64=r.get("rd");
            if algo=="glicko2"&&!r.get::<bool,_>("fixed") {
                rd=game_ratings::GlickoRating{r:value,rd,volatility:r.get::<Option<f64>,_>("vol").unwrap_or(0.06),games:r.get::<i32,_>("games") as u64,last_rated_at:r.get::<Option<chrono::DateTime<Utc>>,_>("last_rated_at").map(|t|t.timestamp())}
                    .displayed_rd(Utc::now().timestamp()).map_err(|error|{
                        tracing::error!(?error,account=%id,"invalid stored rating");
                        ApiError(axum::http::StatusCode::INTERNAL_SERVER_ERROR,"invalid_rating".into())
                    })?;
            }
            let display=if algo=="weng_lin"{(1500.+40.*(value-25.)).round()}else{value.round()};
            Ok(json!({"pool":r.get::<String,_>("pool"),"rating":display,"rd":rd,"games":r.get::<i32,_>("games"),"provisional":if algo=="weng_lin"{rd>2.5}else{rd>110.},"fixed":r.get::<bool,_>("fixed"),"calibrated_at":r.get::<Option<chrono::DateTime<Utc>>,_>("calibrated_at")}))
        }).collect::<ApiResult<Vec<_>>>()?;
    let bot=sqlx::query("SELECT strategy,strategy_version,description FROM bot_profiles WHERE account_id=$1")
        .bind(id).fetch_optional(&state.db).await?.map(|r|json!({"strategy":r.get::<String,_>("strategy"),"strategy_version":r.get::<String,_>("strategy_version"),"description":r.get::<String,_>("description")}));
    let stats:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('game',game_id,'key',key,'value',value) FROM game_stats WHERE account_id=$1").bind(id).fetch_all(&state.db).await?;
    // Game history is private; only the owner's own profile lists recent games.
    let recent: Vec<Value> = if own {
        sqlx::query_scalar("SELECT jsonb_build_object('game',m.game_id,'local_ref',m.local_ref,'status',m.status,'replay_url',g.origin||'/replay/'||m.local_ref::text) FROM matches m JOIN games g ON g.id=m.game_id WHERE m.status='finished' AND EXISTS(SELECT 1 FROM match_players p WHERE p.match_id=m.id AND p.account_id=$1) ORDER BY m.opened_at DESC LIMIT 20").bind(id).fetch_all(&state.db).await?
    } else {
        Vec::new()
    };
    Ok(
        json!({"id":id,"kind":row.get::<String,_>("kind"),"name":if deleted{"Deleted player".to_string()}else{row.get::<String,_>("name")},
        "flag":if deleted{None}else{row.get::<Option<String>,_>("flag")},"ratings":ratings,"bot":bot,"stats":stats,"recent_games":recent}),
    )
}
pub async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = optional_actor(&state, &headers).await?;
    Ok(Json(profile_value(&state, id, me == Some(id)).await?))
}
pub async fn me(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    Ok(Json(profile_value(&state, id, true).await?))
}
#[derive(Deserialize)]
pub struct UpdateProfile {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "profile_flag")]
    pub flag: Option<String>,
    pub appear_offline: Option<bool>,
}
fn profile_flag<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Some(
        Option::<String>::deserialize(deserializer)?.unwrap_or_default(),
    ))
}
pub async fn update_me(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<UpdateProfile>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    if body.name.as_ref().is_some_and(|n| !valid_name(n)) {
        return Err(ApiError::bad("invalid_name"));
    }
    if body
        .flag
        .as_ref()
        .is_some_and(|f| !f.is_empty() && !valid_symbol(f))
    {
        return Err(ApiError::bad("invalid_flag"));
    }
    let mut tx = state.db.begin().await?;
    let row = sqlx::query("SELECT name::text,name_changed_at FROM accounts WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if let Some(name) = &body.name
        && name != &row.get::<String, _>("name")
    {
        let last: Option<chrono::DateTime<Utc>> = row.get("name_changed_at");
        if last.is_some_and(|at| Utc::now() - at < Duration::days(30)) {
            return Err(ApiError::conflict("rename_cooldown"));
        }
        let held:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM held_names WHERE name=$1::citext AND account_id<>$2 AND until_at>now())")
            .bind(name).bind(id).fetch_one(&mut *tx).await?;
        if held {
            return Err(ApiError::conflict("name_reserved"));
        }
        let legacy: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts a JOIN skyjo_legacy_users l ON l.account_id=a.id WHERE a.name=$1::citext AND a.id<>$2 AND a.kind='legacy_unclaimed')",
        )
        .bind(name)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if legacy {
            return Err(ApiError::conflict("name_reserved_skyjo"));
        }
        sqlx::query("INSERT INTO held_names(name,account_id,until_at) VALUES($1,$2,now()+interval '90 days') ON CONFLICT(name) DO UPDATE SET until_at=excluded.until_at")
            .bind(row.get::<String,_>("name")).bind(id).execute(&mut *tx).await?;
        let result = sqlx::query("UPDATE accounts SET name=$2,name_changed_at=now() WHERE id=$1")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await;
        if let Err(e) = result {
            if e.as_database_error()
                .is_some_and(|d| d.is_unique_violation())
            {
                return Err(ApiError::conflict("name_taken"));
            }
            return Err(e.into());
        }
        crate::history::activity(
            &mut tx,
            id,
            "name_changed",
            None,
            None,
            json!({"from":row.get::<String,_>("name"),"to":name}),
        )
        .await?;
    }
    if let Some(flag) = &body.flag {
        sqlx::query("UPDATE accounts SET flag=NULLIF($2,'') WHERE id=$1")
            .bind(id)
            .bind(flag)
            .execute(&mut *tx)
            .await?;
    }
    if let Some(offline) = body.appear_offline {
        sqlx::query("UPDATE accounts SET appear_offline=$2 WHERE id=$1")
            .bind(id)
            .bind(offline)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("INSERT INTO events(kind,payload) VALUES('ProfileChanged',$1)")
        .bind(json!({"account_id":id}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(profile_value(&state, id, true).await?))
}
pub async fn friends(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let rows=sqlx::query("SELECT a.id,a.name::text,a.flag,f.status,f.requested_by,CASE WHEN a.appear_offline OR f.status<>'accepted' THEN '{\"state\":\"offline\"}'::jsonb WHEN p.state IS NOT NULL AND p.state<>'offline' THEN jsonb_build_object('state',p.state,'game',p.game_id,'joinable',p.state='in_lobby' AND p.room_code IS NOT NULL) WHEN a.last_seen_at>now()-interval '20 seconds' THEN '{\"state\":\"online\"}'::jsonb ELSE '{\"state\":\"offline\"}'::jsonb END AS presence FROM friendships f JOIN accounts a ON a.id=CASE WHEN f.a=$1 THEN f.b ELSE f.a END LEFT JOIN LATERAL(SELECT state,game_id,room_code FROM presence WHERE account_id=a.id AND updated_at>now()-interval '45 seconds' ORDER BY updated_at DESC LIMIT 1)p ON true WHERE (f.a=$1 OR f.b=$1) AND a.status='active'")
        .bind(id).fetch_all(&state.db).await?;
    Ok(Json(json!(rows.iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"flag":r.get::<Option<String>,_>("flag"),"status":r.get::<String,_>("status"),"requested_by":r.get::<Uuid,_>("requested_by"),"presence":r.get::<Value,_>("presence")})).collect::<Vec<_>>())))
}
#[derive(Deserialize)]
pub struct FriendRequest {
    pub to: Option<Uuid>,
    pub name: Option<String>,
}
pub async fn friend_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<FriendRequest>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    let to = match body.to {
        Some(id) => id,
        None => sqlx::query_scalar("SELECT id FROM accounts WHERE name=$1")
            .bind(body.name.ok_or_else(|| ApiError::bad("missing_target"))?)
            .fetch_optional(&state.db)
            .await?
            .ok_or_else(ApiError::not_found)?,
    };
    human(&state, to).await?;
    if to == id {
        return Err(ApiError::bad("self_friend"));
    }
    let mut tx = state.db.begin().await?;
    lock_pair(&mut tx, id, to).await?;
    if blocked(&mut tx, id, to).await? {
        return Err(ApiError::forbidden());
    }
    let count:i32=sqlx::query_scalar("INSERT INTO rate_limits(bucket,subject,window_at,count) VALUES('friend_request',$1,date_trunc('day',now()),1) ON CONFLICT(bucket,subject,window_at) DO UPDATE SET count=rate_limits.count+1 RETURNING count")
        .bind(id.as_bytes().to_vec()).fetch_one(&mut *tx).await?;
    if count > 50 {
        return Err(ApiError(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "friend_limit".into(),
        ));
    }
    let (a, b) = if id < to { (id, to) } else { (to, id) };
    let inserted = sqlx::query("INSERT INTO friendships(a,b,status,requested_by) VALUES($1,$2,'pending',$3) ON CONFLICT DO NOTHING").bind(a).bind(b).bind(id).execute(&mut *tx).await?.rows_affected() == 1;
    if inserted {
        crate::history::activity(
            &mut tx,
            id,
            "friend_request_sent",
            Some(to),
            None,
            json!({}),
        )
        .await?;
        crate::history::activity(
            &mut tx,
            to,
            "friend_request_received",
            Some(id),
            None,
            json!({}),
        )
        .await?;
    }
    sqlx::query("INSERT INTO events(account_id,kind,payload) VALUES($1,'friend_request',$2)")
        .bind(to)
        .bind(json!({"from":id}))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn accept_friend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(other): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    human(&state, other).await?;
    let (a, b) = if id < other { (id, other) } else { (other, id) };
    let mut tx = state.db.begin().await?;
    lock_pair(&mut tx, id, other).await?;
    let changed=sqlx::query("UPDATE friendships SET status='accepted' WHERE a=$1 AND b=$2 AND requested_by<>$3 AND NOT EXISTS(SELECT 1 FROM blocks WHERE (blocker=$1 AND blocked=$2) OR (blocker=$2 AND blocked=$1))")
        .bind(a).bind(b).bind(id).execute(&mut *tx).await?.rows_affected();
    if changed == 0 {
        return Err(ApiError::not_found());
    }
    crate::history::activity(
        &mut tx,
        id,
        "friend_accepted",
        Some(other),
        None,
        json!({"by":id}),
    )
    .await?;
    crate::history::activity(
        &mut tx,
        other,
        "friend_accepted",
        Some(id),
        None,
        json!({"by":id}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn remove_friend(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(other): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let (a, b) = if id < other { (id, other) } else { (other, id) };
    let mut tx = state.db.begin().await?;
    lock_pair(&mut tx, id, other).await?;
    let removed =
        sqlx::query("DELETE FROM friendships WHERE a=$1 AND b=$2 RETURNING status,requested_by")
            .bind(a)
            .bind(b)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(row) = removed {
        // Only the actor sees this; a declined requester is not told.
        let kind = match (
            row.get::<String, _>("status").as_str(),
            row.get::<Uuid, _>("requested_by") == id,
        ) {
            ("pending", true) => "friend_request_canceled",
            ("pending", false) => "friend_declined",
            _ => "friend_removed",
        };
        crate::history::activity(&mut tx, id, kind, Some(other), None, json!({})).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn block(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(other): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    human(&state, other).await?;
    if id == other {
        return Err(ApiError::bad("self_block"));
    }
    let mut tx = state.db.begin().await?;
    let (a, b) = if id < other { (id, other) } else { (other, id) };
    lock_pair(&mut tx, id, other).await?;
    let blocked_now =
        sqlx::query("INSERT INTO blocks(blocker,blocked) VALUES($1,$2) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(other)
            .execute(&mut *tx)
            .await?
            .rows_affected()
            == 1;
    if blocked_now {
        crate::history::activity(&mut tx, id, "blocked", Some(other), None, json!({})).await?;
    }
    sqlx::query("DELETE FROM friendships WHERE a=$1 AND b=$2")
        .bind(a)
        .bind(b)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM invites WHERE (from_account=$1 AND to_account=$2) OR (from_account=$2 AND to_account=$1)").bind(id).bind(other).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut queue = state.queue.lock().await;
    let requests = queue
        .requests
        .values()
        .filter(|r| {
            r.entries.iter().any(|e| e.account == id)
                && r.entries.iter().any(|e| e.account == other)
        })
        .map(|r| r.id)
        .collect::<Vec<_>>();
    for request in requests {
        queue.cancel(request, None, Utc::now());
    }
    Ok(Json(json!({"ok":true})))
}
pub async fn unblock(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(other): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let removed = sqlx::query("DELETE FROM blocks WHERE blocker=$1 AND blocked=$2")
        .bind(id)
        .bind(other)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed > 0 {
        crate::history::activity(&mut tx, id, "unblocked", Some(other), None, json!({})).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
pub struct Report {
    pub target: Uuid,
    pub reason: String,
    #[serde(default)]
    pub context: Value,
}
pub async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Report>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    human(&state, body.target).await?;
    if body.reason.is_empty() || body.reason.len() > 2000 {
        return Err(ApiError::bad("invalid_report"));
    }
    sqlx::query("INSERT INTO reports(id,reporter,target,reason,context) VALUES($1,$2,$3,$4,$5)")
        .bind(Uuid::new_v4())
        .bind(id)
        .bind(body.target)
        .bind(body.reason)
        .bind(body.context)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
pub struct Invite {
    pub to: Uuid,
    pub game: String,
    pub room_code: String,
}
pub async fn invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Invite>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    human(&state, id).await?;
    human(&state, body.to).await?;
    if body.room_code.is_empty()
        || body.room_code.len() > 32
        || !body
            .room_code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ApiError::bad("invalid_room"));
    }
    let mut tx = state.db.begin().await?;
    lock_pair(&mut tx, id, body.to).await?;
    let (a, b) = if id < body.to {
        (id, body.to)
    } else {
        (body.to, id)
    };
    let friend: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM friendships WHERE a=$1 AND b=$2 AND status='accepted')",
    )
    .bind(a)
    .bind(b)
    .fetch_one(&mut *tx)
    .await?;
    if !friend || blocked(&mut tx, id, body.to).await? {
        return Err(ApiError::forbidden());
    }
    let origin: String =
        sqlx::query_scalar("SELECT origin FROM games WHERE id=$1 AND accepting_new")
            .bind(&body.game)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(ApiError::not_found)?;
    let invite_id = Uuid::new_v4();
    sqlx::query("INSERT INTO invites(id,from_account,to_account,game_id,room_code,expires_at) VALUES($1,$2,$3,$4,$5,now()+interval '10 minutes')")
        .bind(invite_id).bind(id).bind(body.to).bind(&body.game).bind(&body.room_code).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO events(account_id,kind,payload) VALUES($1,'invite',$2)").bind(body.to)
        .bind(json!({"id":invite_id,"from":id,"game":body.game,"url":format!("{origin}/rooms/{}",body.room_code),"expires_at":Utc::now()+Duration::minutes(10)})).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}
pub async fn my_games(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let rows=sqlx::query("SELECT m.local_ref,m.game_id,m.room_code,m.time_control,g.origin,t.deadline,p.seat=ANY(t.to_move) AS your_turn FROM matches m JOIN match_players p ON p.match_id=m.id JOIN games g ON g.id=m.game_id LEFT JOIN match_turns t ON t.match_id=m.id WHERE p.account_id=$1 AND m.status='open' ORDER BY m.opened_at DESC").bind(id).fetch_all(&state.db).await?;
    Ok(Json(json!(rows.iter().map(|r|json!({"local_ref":r.get::<Uuid,_>("local_ref"),"game":r.get::<String,_>("game_id"),"url":format!("{}/rooms/{}",r.get::<String,_>("origin"),r.get::<String,_>("room_code")),"time_control":r.get::<Value,_>("time_control"),"your_turn":r.get::<Option<bool>,_>("your_turn").unwrap_or(false),"deadline":r.get::<Option<chrono::DateTime<Utc>>,_>("deadline")})).collect::<Vec<_>>())))
}
pub async fn export(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let profile = profile_value(&state, id, true).await?;
    let matches:Vec<Value>=sqlx::query_scalar("SELECT jsonb_build_object('local_ref',m.local_ref,'game',m.game_id,'pool',m.pool,'payload',r.payload) FROM matches m JOIN match_players p ON p.match_id=m.id LEFT JOIN match_results r ON r.match_id=m.id WHERE p.account_id=$1").bind(id).fetch_all(&state.db).await?;
    let mut conn = state.db.acquire().await?;
    let (history, activity) = crate::history::export(&mut conn, id).await?;
    Ok(Json(
        json!({"profile":profile,"matches":matches,"history":history,"activity":activity,"backup_retention_days":28}),
    ))
}

/// Invites from the portal hold a party id; invites from a game hold its room code.
pub fn invite_url(game: &str, origin: &str, code: &str) -> String {
    if Uuid::parse_str(code).is_err() {
        return format!("{origin}/rooms/{code}");
    }
    // This site hosts two games; the portal's tile is the classic one.
    let query = if game == "stratego" {
        "?game=stratego"
    } else {
        ""
    };
    format!("{origin}/party/{code}{query}")
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Party {
    pub game: String,
    #[serde(default)]
    pub to: Vec<Uuid>,
}
/// Create a party link (docs/party-links.md) and invite friends to it. The link is
/// only a random id, so signed-out visitors can have one, but not invite anyone.
pub async fn party(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Party>,
) -> ApiResult<Json<Value>> {
    let id = optional_actor(&state, &headers).await?;
    if let Some(id) = id {
        human(&state, id).await?;
    }
    let to: std::collections::BTreeSet<Uuid> = body.to.into_iter().collect();
    if to.len() > 7 {
        return Err(ApiError::bad("too_many_invites"));
    }
    let mut tx = state.db.begin().await?;
    let origin: String =
        sqlx::query_scalar("SELECT origin FROM games WHERE id=$1 AND accepting_new")
            .bind(&body.game)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::conflict("game_draining"))?;
    let party = Uuid::new_v4();
    let url = invite_url(&body.game, &origin, &party.to_string());
    if to.is_empty() {
        return Ok(Json(json!({"id":party,"url":url})));
    }
    let id = id.ok_or_else(ApiError::unauthorized)?;
    let count:i32=sqlx::query_scalar("INSERT INTO rate_limits(bucket,subject,window_at,count) VALUES('party_invite',$1,date_trunc('day',now()),$2) ON CONFLICT(bucket,subject,window_at) DO UPDATE SET count=rate_limits.count+excluded.count RETURNING count")
        .bind(id.as_bytes().to_vec()).bind(to.len() as i32).fetch_one(&mut *tx).await?;
    if count > 100 {
        return Err(ApiError(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "invite_limit".into(),
        ));
    }
    let mut sent = Vec::new();
    // Sorted ids keep the lock order stable between concurrent parties.
    for friend in to {
        human(&state, friend).await?;
        lock_pair(&mut tx, id, friend).await?;
        let (a, b) = if id < friend {
            (id, friend)
        } else {
            (friend, id)
        };
        let accepted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM friendships WHERE a=$1 AND b=$2 AND status='accepted')",
        )
        .bind(a)
        .bind(b)
        .fetch_one(&mut *tx)
        .await?;
        if !accepted || blocked(&mut tx, id, friend).await? {
            return Err(ApiError::forbidden());
        }
        sqlx::query("DELETE FROM invites WHERE from_account=$1 AND to_account=$2 AND game_id=$3")
            .bind(id)
            .bind(friend)
            .bind(&body.game)
            .execute(&mut *tx)
            .await?;
        let invite = Uuid::new_v4();
        let expires = Utc::now() + Duration::hours(12);
        sqlx::query("INSERT INTO invites(id,from_account,to_account,game_id,room_code,expires_at) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(invite).bind(id).bind(friend).bind(&body.game).bind(party.to_string()).bind(expires).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO events(account_id,kind,payload) VALUES($1,'invite',$2)")
            .bind(friend)
            .bind(json!({"id":invite,"from":id,"game":body.game,"url":url,"expires_at":expires}))
            .execute(&mut *tx)
            .await?;
        sent.push((friend, invite));
    }
    let name: String = sqlx::query_scalar("SELECT name::text FROM accounts WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    // Push services can be slow; the host should not wait for them.
    tokio::spawn(async move {
        crate::push_delivery::for_invites(&state, &body.game, &name, &sent).await;
    });
    Ok(Json(json!({"id":party,"url":url})))
}
pub async fn my_invites(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    let rows=sqlx::query("SELECT i.id,i.game_id,i.room_code,i.expires_at,g.origin,a.id AS sender,a.name::text,a.flag FROM invites i JOIN games g ON g.id=i.game_id JOIN accounts a ON a.id=i.from_account WHERE i.to_account=$1 AND i.expires_at>now() AND a.status='active' ORDER BY i.expires_at DESC LIMIT 20")
        .bind(id).fetch_all(&state.db).await?;
    Ok(Json(json!(rows.iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"game":r.get::<String,_>("game_id"),"url":invite_url(&r.get::<String,_>("game_id"),&r.get::<String,_>("origin"),&r.get::<String,_>("room_code")),"expires_at":r.get::<chrono::DateTime<Utc>,_>("expires_at"),"from":{"id":r.get::<Uuid,_>("sender"),"name":r.get::<String,_>("name"),"flag":r.get::<Option<String>,_>("flag")}})).collect::<Vec<_>>())))
}
pub async fn dismiss_invite(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(invite): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let id = actor(&state, &headers).await?;
    sqlx::query("DELETE FROM invites WHERE id=$1 AND (to_account=$2 OR from_account=$2)")
        .bind(invite)
        .bind(id)
        .execute(&state.db)
        .await?;
    Ok(Json(json!({"ok":true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_images_or_bot_impersonation() {
        assert!(valid_name("Dante_12"));
        assert!(!valid_name("CommanderBot"));
        assert!(!valid_name("admin"));
        assert!(valid_symbol("US"));
        assert!(valid_symbol("🎲"));
        assert!(!valid_symbol("🤖"));
        assert!(!valid_symbol("https://example.com/a.png"));
    }
}
