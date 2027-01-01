//! Games played in person and scored by hand. The recorder saves the score sheet,
//! and other players claim their seats with single-use links. These games are
//! unverified: never rated, never replayed. See `docs/manual-games.md`.
use crate::{
    AppState,
    error::{ApiError, ApiResult},
    history::{self, Report, Seat},
};
use axum::{
    Json,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Row};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const MAX_PLAYERS: usize = 20;
pub const MAX_ROUNDS: usize = 100;
pub const MAX_NAME: usize = 40;
pub const MAX_RECORD_BYTES: usize = 64 * 1024;
pub const MAX_SCORE: i64 = 1_000_000;
const CLAIM_DAYS: i64 = 30;
const SAVES_PER_HOUR: i32 = 120;
const LINKS_PER_HOUR: i32 = 100;
const CLAIMS_PER_HOUR: i32 = 30;

/// The registry id and score direction of each game that has a score sheet.
/// Which direction wins is the only rule the service knows; per-round scores
/// are the client's own, already applied.
pub fn manual_game(id: &str) -> Option<(&'static str, &'static str)> {
    match id {
        "skyjo" => Some(("skyjo", "asc")),
        "fivecrowns" | "five-crowns" => Some(("fivecrowns", "asc")),
        "flip7" => Some(("flip7", "desc")),
        "rage" => Some(("rage", "desc")),
        _ => None,
    }
}

/// A validated score sheet. Totals and places are recomputed here, never read
/// from the client's `result`.
#[derive(Debug)]
pub struct Sheet {
    pub game: &'static str,
    pub order: &'static str,
    pub client_id: Uuid,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: DateTime<Utc>,
    /// `(seat_id, name)` in seat order.
    pub players: Vec<(String, String)>,
    pub rounds: usize,
    pub totals: Vec<i64>,
    pub places: Vec<i32>,
}

impl Sheet {
    pub fn winners(&self) -> Vec<&str> {
        self.players
            .iter()
            .zip(&self.places)
            .filter(|(_, p)| **p == 1)
            .map(|((s, _), _)| s.as_str())
            .collect()
    }
    fn index(&self, seat: &str) -> Option<usize> {
        self.players.iter().position(|(s, _)| s == seat)
    }
}

fn seat_id_ok(seat: &str) -> bool {
    (1..=32).contains(&seat.len())
        && seat
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn time(value: Option<&Value>) -> ApiResult<Option<DateTime<Utc>>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => DateTime::parse_from_rfc3339(s)
            .map(|t| Some(t.with_timezone(&Utc)))
            .map_err(|_| ApiError::bad("invalid_manual_game")),
        _ => Err(ApiError::bad("invalid_manual_game")),
    }
}

/// Checks a score sheet as the browser stores it.
pub fn parse(record: &Value) -> ApiResult<Sheet> {
    let bad = || ApiError::bad("invalid_manual_game");
    if serde_json::to_vec(record).map_or(true, |v| v.len() > MAX_RECORD_BYTES) {
        return Err(ApiError::bad("manual_game_too_large"));
    }
    let object = record.as_object().ok_or_else(bad)?;
    if object.get("version") != Some(&json!(1)) || object.get("kind") != Some(&json!("manual")) {
        return Err(bad());
    }
    let (game, order) = object
        .get("game")
        .and_then(Value::as_str)
        .and_then(manual_game)
        .ok_or_else(|| ApiError::bad("unknown_game"))?;
    let client_id = object
        .get("id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .ok_or_else(bad)?;
    let started_at = time(object.get("startedAt"))?;
    let finished_at =
        time(object.get("finishedAt"))?.ok_or_else(|| ApiError::bad("manual_game_unfinished"))?;
    let players = object
        .get("players")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    if players.is_empty() || players.len() > MAX_PLAYERS {
        return Err(ApiError::bad("manual_game_players"));
    }
    let mut seats = Vec::with_capacity(players.len());
    for player in players {
        let seat = player
            .get("seatId")
            .and_then(Value::as_str)
            .filter(|s| seat_id_ok(s))
            .ok_or_else(bad)?;
        let name = player
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| {
                !n.is_empty() && n.chars().count() <= MAX_NAME && !n.chars().any(char::is_control)
            })
            .ok_or_else(|| ApiError::bad("invalid_manual_name"))?;
        if seats.iter().any(|(s, _): &(String, String)| s == seat) {
            return Err(bad());
        }
        seats.push((seat.to_owned(), name.to_owned()));
    }
    let rounds = object
        .get("rounds")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    if rounds.is_empty() || rounds.len() > MAX_ROUNDS {
        return Err(ApiError::bad("manual_game_rounds"));
    }
    let mut totals = vec![0i64; seats.len()];
    for round in rounds {
        let scores = round
            .get("scores")
            .and_then(Value::as_object)
            .ok_or_else(bad)?;
        if scores.len() != seats.len() {
            return Err(ApiError::bad("invalid_manual_score"));
        }
        for (i, (seat, _)) in seats.iter().enumerate() {
            let score = scores
                .get(seat)
                .and_then(Value::as_i64)
                .filter(|s| s.abs() <= MAX_SCORE)
                .ok_or_else(|| ApiError::bad("invalid_manual_score"))?;
            totals[i] += score;
        }
    }
    let better = |a: i64, b: i64| if order == "asc" { a < b } else { a > b };
    let places = totals
        .iter()
        .map(|t| 1 + totals.iter().filter(|o| better(**o, *t)).count() as i32)
        .collect();
    Ok(Sheet {
        game,
        order,
        client_id,
        started_at,
        finished_at,
        players: seats,
        rounds: rounds.len(),
        totals,
        places,
    })
}

/// The history report for a sheet, with the seats that are linked to accounts.
fn report(sheet: &Sheet, links: &BTreeMap<String, Uuid>, received: DateTime<Utc>) -> Report {
    let ended_at = sheet.finished_at.min(received);
    let started_at = sheet
        .started_at
        .filter(|s| *s <= ended_at && ended_at - *s <= Duration::days(60));
    let tied = sheet.places.iter().filter(|p| **p == 1).count() > 1;
    let seats = sheet
        .players
        .iter()
        .enumerate()
        .map(|(i, (seat, name))| {
            let account = links.get(seat).copied();
            let place = sheet.places[i];
            Seat {
                seat: i as i32,
                account_id: account,
                kind: if account.is_some() {
                    "full"
                } else {
                    "anonymous"
                }
                .into(),
                display_name: Some(name.clone()),
                bot: None,
                result: match (place, tied) {
                    (1, true) => "draw",
                    (1, false) => "win",
                    _ => "loss",
                }
                .into(),
                place: Some(place),
                end: "completed".into(),
                score: Some(sheet.totals[i] as f64),
                scores: BTreeMap::from([("total".into(), sheet.totals[i] as f64)]),
                side: None,
                facets: Map::new(),
            }
        })
        .collect();
    Report {
        schema: history::SCHEMA,
        started_at,
        ended_at,
        duration_secs: started_at.map_or(0, |s| (ended_at - s).num_seconds().max(0) as u64),
        moves: sheet.rounds as u64,
        end: "completed".into(),
        rated: false,
        pool: String::new(),
        variant: String::new(),
        rules_version: "manual".into(),
        engine_build: String::new(),
        score_order: Some(sheet.order.into()),
        seats,
        metadata: json!({}),
        facets: Map::from_iter([("mode".to_string(), json!("manual"))]),
        replay: history::ReplayRef {
            available: Some(false),
            format: None,
            sha256: None,
            bytes: None,
        },
    }
}

/// Rewrites a manual game's history rows from its sheet and current links.
async fn rebuild(conn: &mut PgConnection, id: Uuid) -> ApiResult<()> {
    let row = sqlx::query("SELECT m.record,m.recorder,m.recorder_seat,m.updated_at,h.local_ref,h.received_at FROM manual_games m JOIN history_games h ON h.id=m.history_id WHERE m.history_id=$1")
        .bind(id).fetch_one(&mut *conn).await?;
    let sheet = parse(&row.get::<Value, _>("record"))?;
    let mut links = BTreeMap::new();
    let linked = sqlx::query("SELECT s.seat_id,s.account_id FROM manual_seats s JOIN accounts a ON a.id=s.account_id WHERE s.history_id=$1 AND a.kind='full' AND a.status<>'deleted'")
        .bind(id).fetch_all(&mut *conn).await?;
    for r in linked {
        links.insert(
            r.get::<String, _>("seat_id"),
            r.get::<Uuid, _>("account_id"),
        );
    }
    if let Some(seat) = row.get::<Option<String>, _>("recorder_seat") {
        let recorder: Uuid = row.get("recorder");
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE id=$1 AND kind='full' AND status<>'deleted')",
        )
        .bind(recorder)
        .fetch_one(&mut *conn)
        .await?;
        if active {
            links.insert(seat, recorder);
        }
    }
    // Saving the same sheet again must not move it in anyone's history.
    let received = row
        .get::<DateTime<Utc>, _>("received_at")
        .max(row.get("updated_at"));
    let report = report(&sheet, &links, received);
    history::insert(
        &mut *conn,
        sheet.game,
        row.get("local_ref"),
        &report,
        "manual",
        None,
        Some(id),
    )
    .await?;
    let accounts = links.values().copied().collect::<Vec<_>>();
    sqlx::query("DELETE FROM activity WHERE history_id=$1 AND kind='game_finished' AND NOT account_id=ANY($2)")
        .bind(id).bind(&accounts).execute(&mut *conn).await?;
    // Someone who is no longer in the game no longer shares it.
    sqlx::query("DELETE FROM manual_shares WHERE history_id=$1 AND NOT account_id=ANY($2) AND account_id<>$3")
        .bind(id).bind(&accounts).bind(row.get::<Uuid, _>("recorder")).execute(&mut *conn).await?;
    Ok(())
}

async fn full_account(conn: &mut PgConnection, me: Uuid) -> ApiResult<()> {
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM accounts WHERE id=$1 AND status='active'")
            .bind(me)
            .fetch_optional(&mut *conn)
            .await?;
    match kind.as_deref() {
        Some("full") => Ok(()),
        // Only saved accounts keep history (docs/history.md).
        Some("guest") => Err(ApiError(
            StatusCode::FORBIDDEN,
            "full_account_required".into(),
        )),
        _ => Err(ApiError::forbidden()),
    }
}

async fn limit(
    conn: &mut PgConnection,
    bucket: &str,
    me: Uuid,
    maximum: i32,
    code: &str,
) -> ApiResult<()> {
    let count: i32 = sqlx::query_scalar("INSERT INTO rate_limits(bucket,subject,window_at,count) VALUES($1,$2,date_trunc('hour',now()),1) ON CONFLICT(bucket,subject,window_at) DO UPDATE SET count=rate_limits.count+1 RETURNING count")
        .bind(bucket).bind(me.as_bytes().to_vec()).fetch_one(conn).await?;
    if count > maximum {
        return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, code.into()));
    }
    Ok(())
}

fn name_sql(column: &str) -> String {
    format!(
        "CASE WHEN {column}.status='deleted' THEN 'Deleted player' ELSE {column}.name::text END"
    )
}

/// What the recorder sees: every seat, who holds it and whether a link is out.
async fn summary(conn: &mut PgConnection, id: Uuid, with_record: bool) -> ApiResult<Value> {
    let row = sqlx::query(&format!("SELECT m.*,g.display_name,h.started_at,h.ended_at,r.id AS recorder_id,{} AS recorder_name FROM manual_games m JOIN history_games h ON h.id=m.history_id JOIN games g ON g.id=m.game_id JOIN accounts r ON r.id=m.recorder WHERE m.history_id=$1", name_sql("r")))
        .bind(id).fetch_one(&mut *conn).await?;
    let record: Value = row.get("record");
    let sheet = parse(&record)?;
    let seats = sqlx::query(&format!("SELECT s.seat_id,s.account_id,{} AS name,s.claim_expires_at FROM manual_seats s LEFT JOIN accounts a ON a.id=s.account_id WHERE s.history_id=$1", name_sql("a")))
        .bind(id).fetch_all(&mut *conn).await?;
    let recorder_seat: Option<String> = row.get("recorder_seat");
    let recorder =
        json!({"id":row.get::<Uuid,_>("recorder_id"),"name":row.get::<String,_>("recorder_name")});
    let players = sheet
        .players
        .iter()
        .enumerate()
        .map(|(i, (seat, name))| {
            let found = seats.iter().find(|r| &r.get::<String, _>("seat_id") == seat);
            let account = found.and_then(|r| r.get::<Option<Uuid>, _>("account_id"));
            let expires = found
                .and_then(|r| r.get::<Option<DateTime<Utc>>, _>("claim_expires_at"))
                .filter(|t| *t > Utc::now());
            let (status, holder) = if recorder_seat.as_deref() == Some(seat.as_str()) {
                ("recorder", recorder.clone())
            } else if let Some(account) = account {
                (
                    "claimed",
                    json!({"id":account,"name":found.and_then(|r| r.get::<Option<String>,_>("name"))}),
                )
            } else if expires.is_some() {
                ("link_pending", Value::Null)
            } else {
                ("open", Value::Null)
            };
            json!({"seat_id":seat,"name":name,"total":sheet.totals[i],"place":sheet.places[i],
                "status":status,"account":holder,"link_expires_at":expires})
        })
        .collect::<Vec<_>>();
    let mut value = json!({
        "id": id, "client_id": sheet.client_id, "game": sheet.game,
        "game_name": row.get::<String,_>("display_name"), "kind": "manual", "verified": false,
        "started_at": row.get::<Option<DateTime<Utc>>,_>("started_at"),
        "ended_at": row.get::<DateTime<Utc>,_>("ended_at"),
        "updated_at": row.get::<DateTime<Utc>,_>("updated_at"),
        "score_order": sheet.order, "rounds": sheet.rounds, "recorder_seat": recorder_seat,
        "recorded_by": recorder, "players": players, "winners": sheet.winners(),
    });
    if with_record {
        value["record"] = record;
    }
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Save {
    game: Value,
    #[serde(default)]
    recorder_seat: Option<String>,
}

/// `POST /v1/me/manual-games`: create or update by the sheet's own `id`.
pub async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Save>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let sheet = parse(&body.game)?;
    if !state.config.games.iter().any(|g| g.id == sheet.game) {
        return Err(ApiError::bad("unknown_game"));
    }
    if body
        .recorder_seat
        .as_ref()
        .is_some_and(|s| sheet.index(s).is_none())
    {
        return Err(ApiError::bad("invalid_recorder_seat"));
    }
    let hash = crate::matches::canonical_hash(&body.game);
    let mut tx = state.db.begin().await?;
    full_account(&mut tx, me).await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,4))")
        .bind(format!("{me}:{}", sheet.client_id))
        .execute(&mut *tx)
        .await?;
    let existing = sqlx::query("SELECT history_id,game_id,record_sha256,recorder_seat FROM manual_games WHERE recorder=$1 AND client_id=$2 FOR UPDATE")
        .bind(me).bind(sheet.client_id).fetch_optional(&mut *tx).await?;
    if let Some(row) = &existing {
        let id: Uuid = row.get("history_id");
        if row.get::<String, _>("game_id") != sheet.game {
            return Err(ApiError::conflict("manual_game_mismatch"));
        }
        if row.get::<Vec<u8>, _>("record_sha256") == hash
            && row.get::<Option<String>, _>("recorder_seat") == body.recorder_seat
        {
            let value = summary(&mut tx, id, false).await?;
            tx.commit().await?;
            return Ok(Json(json!({"status":"unchanged","game":value})));
        }
    }
    limit(
        &mut tx,
        "manual_save",
        me,
        SAVES_PER_HOUR,
        "manual_save_limit",
    )
    .await?;
    let status = if let Some(row) = existing {
        let id: Uuid = row.get("history_id");
        if let Some(seat) = &body.recorder_seat {
            let taken: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM manual_seats WHERE history_id=$1 AND ((seat_id=$2 AND account_id IS NOT NULL) OR account_id=$3))")
                .bind(id).bind(seat).bind(me).fetch_one(&mut *tx).await?;
            if taken {
                return Err(ApiError::conflict("seat_claimed"));
            }
        }
        let seat_ids = sheet
            .players
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>();
        // A seat that is gone loses its claim and its link; the recorder's own seat has no link.
        sqlx::query(
            "DELETE FROM manual_seats WHERE history_id=$1 AND (NOT seat_id=ANY($2) OR seat_id=$3)",
        )
        .bind(id)
        .bind(&seat_ids)
        .bind(&body.recorder_seat)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE manual_games SET record=$2,record_sha256=$3,recorder_seat=$4,updated_at=now() WHERE history_id=$1")
            .bind(id).bind(&body.game).bind(&hash).bind(&body.recorder_seat).execute(&mut *tx).await?;
        rebuild(&mut tx, id).await?;
        ("updated", id)
    } else {
        let mut links = BTreeMap::new();
        if let Some(seat) = &body.recorder_seat {
            links.insert(seat.clone(), me);
        }
        let report = report(&sheet, &links, Utc::now());
        // Never the client's id, so a sheet cannot take a real game's reference.
        let local = Uuid::new_v4();
        let id = history::insert(&mut tx, sheet.game, local, &report, "manual", None, None).await?;
        sqlx::query("INSERT INTO manual_games(history_id,recorder,client_id,game_id,record,record_sha256,recorder_seat) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(me).bind(sheet.client_id).bind(sheet.game).bind(&body.game).bind(&hash).bind(&body.recorder_seat)
            .execute(&mut *tx).await?;
        ("stored", id)
    };
    let value = summary(&mut tx, status.1, false).await?;
    tx.commit().await?;
    Ok(Json(json!({"status":status.0,"game":value})))
}

async fn mine(conn: &mut PgConnection, me: Uuid, client: Uuid) -> ApiResult<Uuid> {
    sqlx::query_scalar(
        "SELECT history_id FROM manual_games WHERE recorder=$1 AND client_id=$2 FOR UPDATE",
    )
    .bind(me)
    .bind(client)
    .fetch_optional(conn)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// `GET /v1/me/manual-games/{client_id}`: the recorder's sheet and seat status.
pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let id = mine(&mut tx, me, client).await?;
    let value = summary(&mut tx, id, true).await?;
    tx.commit().await?;
    Ok(Json(value))
}

/// `DELETE /v1/me/manual-games/{client_id}`: removes it from every history.
pub async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let id = match mine(&mut tx, me, client).await {
        Ok(id) => id,
        Err(error) if error.0 == StatusCode::NOT_FOUND => {
            return Ok(Json(json!({"deleted":false})));
        }
        Err(error) => return Err(error),
    };
    sqlx::query("DELETE FROM activity WHERE history_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM history_games WHERE id=$1 AND source='manual'")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"deleted":true})))
}

/// `GET /v1/me/manual-games`: games this account recorded, most recently saved first.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let params: Vec<(String, String)> =
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let one = |key: &str| {
        params
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    let limit: i64 = one("limit")
        .map(str::parse)
        .transpose()
        .map_err(|_| ApiError::bad("invalid_filter"))?
        .unwrap_or(25)
        .clamp(1, 100);
    let game = one("game").map(|g| manual_game(g).map_or(g, |(id, _)| id).to_owned());
    let (after_at, after_id) = match one("cursor") {
        Some(raw) => {
            let cursor: Value = URL_SAFE_NO_PAD
                .decode(raw)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .ok_or_else(|| ApiError::bad("invalid_cursor"))?;
            let at = cursor
                .get("t")
                .and_then(|v| serde_json::from_value::<DateTime<Utc>>(v.clone()).ok());
            let id = cursor
                .get("id")
                .and_then(|v| serde_json::from_value::<Uuid>(v.clone()).ok());
            match (at, id) {
                (Some(at), Some(id)) => (Some(at), Some(id)),
                _ => return Err(ApiError::bad("invalid_cursor")),
            }
        }
        None => (None, None),
    };
    let mut tx = state.db.begin().await?;
    let rows = sqlx::query("SELECT history_id,updated_at FROM manual_games WHERE recorder=$1 AND ($2::text IS NULL OR game_id=$2) AND ($3::timestamptz IS NULL OR (updated_at,history_id)<($3,$4)) ORDER BY updated_at DESC,history_id DESC LIMIT $5")
        .bind(me).bind(&game).bind(after_at).bind(after_id).bind(limit + 1).fetch_all(&mut *tx).await?;
    let more = rows.len() as i64 > limit;
    let mut items = Vec::new();
    for row in rows.iter().take(limit as usize) {
        items.push(summary(&mut tx, row.get("history_id"), false).await?);
    }
    tx.commit().await?;
    let next = more.then(|| {
        let last = &rows[limit as usize - 1];
        URL_SAFE_NO_PAD.encode(
            json!({"t":last.get::<DateTime<Utc>,_>("updated_at"),"id":last.get::<Uuid,_>("history_id")})
                .to_string(),
        )
    });
    Ok(Json(json!({"items":items,"next_cursor":next})))
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Seats {
    #[serde(default)]
    seats: Option<Vec<String>>,
}

/// `POST /v1/me/manual-games/{client_id}/claim-links`: a new link for each seat
/// asked for (by default every open seat but the recorder's). A seat's earlier
/// link stops working.
pub async fn create_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client): Path<Uuid>,
    body: Option<Json<Seats>>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    full_account(&mut tx, me).await?;
    let id = mine(&mut tx, me, client).await?;
    let row = sqlx::query("SELECT record,recorder_seat FROM manual_games WHERE history_id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let sheet = parse(&row.get::<Value, _>("record"))?;
    let recorder_seat: Option<String> = row.get("recorder_seat");
    let claimed: BTreeSet<String> = sqlx::query_scalar(
        "SELECT seat_id FROM manual_seats WHERE history_id=$1 AND account_id IS NOT NULL",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let open = |s: &String| recorder_seat.as_ref() != Some(s) && !claimed.contains(s);
    let wanted = match body.and_then(|Json(b)| b.seats) {
        Some(seats) => {
            if seats.len() > MAX_PLAYERS || seats.iter().any(|s| sheet.index(s).is_none()) {
                return Err(ApiError::bad("invalid_seat"));
            }
            if seats.iter().any(|s| !open(s)) {
                return Err(ApiError::conflict("seat_claimed"));
            }
            seats.into_iter().collect::<BTreeSet<_>>()
        }
        None => sheet
            .players
            .iter()
            .map(|(s, _)| s.clone())
            .filter(open)
            .collect(),
    };
    if !wanted.is_empty() {
        limit(
            &mut tx,
            "manual_links",
            me,
            LINKS_PER_HOUR,
            "manual_link_limit",
        )
        .await?;
    }
    let mut links = Vec::new();
    for (seat, name) in &sheet.players {
        if !wanted.contains(seat) {
            continue;
        }
        let token = crate::auth::random_token();
        let expires: DateTime<Utc> = sqlx::query_scalar("INSERT INTO manual_seats(history_id,seat_id,claim_hash,claim_expires_at) VALUES($1,$2,$3,now()+make_interval(days=>$4)) ON CONFLICT(history_id,seat_id) DO UPDATE SET claim_hash=excluded.claim_hash,claim_expires_at=excluded.claim_expires_at WHERE manual_seats.account_id IS NULL RETURNING claim_expires_at")
            .bind(id).bind(seat).bind(crate::auth::hash(&token)).bind(CLAIM_DAYS as i32)
            .fetch_one(&mut *tx).await?;
        links.push(json!({"seat_id":seat,"name":name,
            "url":format!("{}/accounts/manual/claim#{token}", state.config.public_origin),
            "expires_at":expires}));
    }
    tx.commit().await?;
    Ok(Json(json!({"links":links})))
}

fn seats_param(query: Option<String>) -> Vec<String> {
    url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .into_owned()
        .filter(|(k, _)| k == "seat")
        .map(|(_, v)| v)
        .collect()
}

/// `DELETE /v1/me/manual-games/{client_id}/claim-links[?seat=...]`: revokes
/// pending links, all of them without `seat`.
pub async fn revoke_links(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(client): Path<Uuid>,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let seats = seats_param(query);
    let mut tx = state.db.begin().await?;
    let id = mine(&mut tx, me, client).await?;
    let revoked = sqlx::query("DELETE FROM manual_seats WHERE history_id=$1 AND account_id IS NULL AND (cardinality($2::text[])=0 OR seat_id=ANY($2))")
        .bind(id).bind(&seats).execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(Json(json!({"revoked":revoked})))
}

/// `DELETE /v1/me/manual-games/{client_id}/seats/{seat_id}`: the recorder removes
/// someone's claim, for example one made by the wrong person.
pub async fn release_seat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((client, seat)): Path<(Uuid, String)>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let id = mine(&mut tx, me, client).await?;
    let released = sqlx::query("DELETE FROM manual_seats WHERE history_id=$1 AND seat_id=$2")
        .bind(id)
        .bind(&seat)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    rebuild(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(json!({"released":released > 0})))
}

/// No `Debug`: the token must not reach a log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    token: String,
    /// Which seat to take, for a link to the whole game.
    #[serde(default)]
    seat: Option<String>,
}

/// The game a link offers, locked for the rest of the transaction, and its seat.
/// A link to the whole game has no seat: the player picks one.
async fn find(conn: &mut PgConnection, me: Uuid, token: &str) -> ApiResult<(Uuid, Option<String>)> {
    limit(
        &mut *conn,
        "manual_claim",
        me,
        CLAIMS_PER_HOUR,
        "manual_claim_limit",
    )
    .await?;
    if token.len() > 128 {
        return Err(ApiError::bad("claim_link_invalid"));
    }
    let invalid = || ApiError(StatusCode::NOT_FOUND, "claim_link_invalid".into());
    let hash = crate::auth::hash(token);
    let id: Uuid = sqlx::query_scalar("SELECT history_id FROM manual_seats WHERE claim_hash=$1 UNION ALL SELECT history_id FROM manual_games WHERE claim_hash=$1")
        .bind(&hash)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(invalid)?;
    // The game first, in the same order as saving, then the seat again.
    sqlx::query("SELECT 1 FROM manual_games WHERE history_id=$1 FOR UPDATE")
        .bind(id)
        .execute(&mut *conn)
        .await?;
    let seat: Option<String> = sqlx::query_scalar("SELECT seat_id FROM manual_seats WHERE history_id=$1 AND claim_hash=$2 AND claim_expires_at>now() AND account_id IS NULL UNION ALL SELECT NULL FROM manual_games WHERE history_id=$1 AND claim_hash=$2 AND claim_expires_at>now()")
        .bind(id).bind(&hash).fetch_optional(&mut *conn).await?
        .ok_or_else(invalid)?;
    Ok((id, seat))
}

/// No `Debug`, like `Claim`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    token: String,
}

/// The seat this account already holds in a game, if any.
async fn held(conn: &mut PgConnection, id: Uuid, me: Uuid) -> ApiResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT seat_id FROM manual_seats WHERE history_id=$1 AND account_id=$2 UNION ALL SELECT recorder_seat FROM manual_games WHERE history_id=$1 AND recorder=$2 AND recorder_seat IS NOT NULL LIMIT 1")
        .bind(id).bind(me).fetch_optional(conn).await?)
}

/// `POST /v1/manual-claims/check`: what a link offers, without using it.
pub async fn check(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Claim>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let (id, seat) = find(&mut tx, me, &body.token).await?;
    let you = held(&mut tx, id, me).await?;
    let kind: Option<String> =
        sqlx::query_scalar("SELECT kind FROM accounts WHERE id=$1 AND status='active'")
            .bind(me)
            .fetch_optional(&mut *tx)
            .await?;
    let full = summary(&mut tx, id, false).await?;
    // Commit the attempt count, not a claim.
    tx.commit().await?;
    let players = full["players"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            json!({"seat_id":p["seat_id"],"name":p["name"],"total":p["total"],"place":p["place"],
            "claimed":p["status"]=="claimed" || p["status"]=="recorder"})
        })
        .collect::<Vec<_>>();
    let reason = if kind.as_deref() != Some("full") {
        Some("full_account_required")
    } else if you.is_some() {
        Some("already_in_game")
    } else if players.iter().all(|p| p["claimed"] == true) {
        Some("all_seats_claimed")
    } else {
        None
    };
    Ok(Json(json!({
        "game": full["game"], "game_name": full["game_name"], "kind": "manual", "verified": false,
        "ended_at": full["ended_at"], "score_order": full["score_order"], "rounds": full["rounds"],
        "recorded_by": {"name": full["recorded_by"]["name"]}, "seat_id": seat,
        "players": players, "winners": full["winners"], "your_seat": you,
        "can_claim": reason.is_none(), "reason": reason,
    })))
}

/// `POST /v1/manual-claims/claim`: links the seat to the signed-in saved account.
pub async fn claim(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Claim>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let (id, seat) = find(&mut tx, me, &body.token).await?;
    full_account(&mut tx, me).await?;
    if held(&mut tx, id, me).await?.is_some() {
        return Err(ApiError::conflict("already_in_game"));
    }
    let seat = match seat {
        Some(seat) => seat,
        None => {
            let seat = body.seat.ok_or_else(|| ApiError::bad("invalid_seat"))?;
            let row =
                sqlx::query("SELECT record,recorder_seat FROM manual_games WHERE history_id=$1")
                    .bind(id)
                    .fetch_one(&mut *tx)
                    .await?;
            if parse(&row.get::<Value, _>("record"))?
                .index(&seat)
                .is_none()
            {
                return Err(ApiError::bad("invalid_seat"));
            }
            if row.get::<Option<String>, _>("recorder_seat").as_ref() == Some(&seat) {
                return Err(ApiError::conflict("seat_claimed"));
            }
            seat
        }
    };
    // Taking a seat also uses up any link that was sent for it alone.
    let claimed = sqlx::query("INSERT INTO manual_seats(history_id,seat_id,account_id,claimed_at) VALUES($1,$2,$3,now()) ON CONFLICT(history_id,seat_id) DO UPDATE SET account_id=excluded.account_id,claimed_at=now(),claim_hash=NULL,claim_expires_at=NULL WHERE manual_seats.account_id IS NULL")
        .bind(id).bind(&seat).bind(me).execute(&mut *tx).await?.rows_affected();
    if claimed == 0 {
        return Err(ApiError::conflict("seat_claimed"));
    }
    rebuild(&mut tx, id).await?;
    let row = sqlx::query("SELECT recorder,game_id FROM manual_games WHERE history_id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let recorder: Uuid = row.get("recorder");
    let game: String = row.get("game_id");
    history::activity(
        &mut tx,
        recorder,
        "manual_seat_claimed",
        Some(me),
        Some(&game),
        json!({"seat_id":seat}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"history_id":id,"seat_id":seat,"history_url":"/accounts/history"}),
    ))
}

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    /// Anyone with the link sees the scorecard.
    View,
    /// Players with a saved account pick their seat and keep the game.
    Claim,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sharing {
    kind: Kind,
}

/// The game, locked, if this account plays in it or recorded it.
/// Returns whether it is the recorder.
async fn sharer(conn: &mut PgConnection, me: Uuid, id: Uuid) -> ApiResult<bool> {
    let recorder: Uuid = sqlx::query_scalar("SELECT m.recorder FROM manual_games m WHERE m.history_id=$1 AND (m.recorder=$2 OR EXISTS(SELECT 1 FROM manual_seats s WHERE s.history_id=$1 AND s.account_id=$2)) FOR UPDATE")
        .bind(id).bind(me).fetch_optional(conn).await?
        .ok_or_else(ApiError::not_found)?;
    Ok(recorder == me)
}

/// This player's links to a game. `made` is a claim link's token, which only
/// the answer that makes it can show.
async fn sharing(
    conn: &mut PgConnection,
    state: &AppState,
    me: Uuid,
    id: Uuid,
    recorder: bool,
    made: Option<String>,
) -> ApiResult<Value> {
    let link = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT preview_id,token FROM manual_shares WHERE history_id=$1 AND account_id=$2",
    )
    .bind(id)
    .bind(me)
    .fetch_optional(&mut *conn)
    .await?;
    let url = link.map(|(preview, token)| {
        format!(
            "{}/accounts/scorecard/{preview}#{token}",
            state.config.public_origin
        )
    });
    if !recorder {
        return Ok(json!({"url":url,"claim":null}));
    }
    let full = summary(&mut *conn, id, false).await?;
    let open = full["players"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["status"] == "open" || p["status"] == "link_pending")
        .map(|p| p["name"].clone())
        .collect::<Vec<_>>();
    let expires: Option<DateTime<Utc>> = sqlx::query_scalar("SELECT CASE WHEN claim_expires_at>now() THEN claim_expires_at END FROM manual_games WHERE history_id=$1")
        .bind(id).fetch_one(&mut *conn).await?;
    Ok(json!({"url":url,"claim":{
        "url": made.map(|token| format!("{}/accounts/manual/claim#{token}", state.config.public_origin)),
        "expires_at": expires, "open_seats": open,
    }}))
}

/// `GET /v1/me/history/{id}/share`: this player's links to a manual game.
pub async fn share_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let recorder = sharer(&mut tx, me, id).await?;
    let value = sharing(&mut tx, &state, me, id, recorder, None).await?;
    tx.commit().await?;
    Ok(Json(value))
}

/// `POST /v1/me/history/{id}/share`: turns on the view-only link, which stays the
/// same while it is on, or makes a new claim link, which ends the one before.
pub async fn share(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Json(body): Json<Sharing>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    full_account(&mut tx, me).await?;
    let recorder = sharer(&mut tx, me, id).await?;
    if body.kind == Kind::Claim && !recorder {
        return Err(ApiError::forbidden());
    }
    limit(
        &mut tx,
        "manual_links",
        me,
        LINKS_PER_HOUR,
        "manual_link_limit",
    )
    .await?;
    let token = crate::auth::random_token();
    let made = match body.kind {
        Kind::View => {
            sqlx::query("INSERT INTO manual_shares(history_id,account_id,token) VALUES($1,$2,$3) ON CONFLICT(history_id,account_id) DO NOTHING")
                .bind(id).bind(me).bind(&token).execute(&mut *tx).await?;
            None
        }
        Kind::Claim => {
            sqlx::query("UPDATE manual_games SET claim_hash=$2,claim_expires_at=now()+make_interval(days=>$3) WHERE history_id=$1")
                .bind(id).bind(crate::auth::hash(&token)).bind(CLAIM_DAYS as i32).execute(&mut *tx).await?;
            Some(token)
        }
    };
    let value = sharing(&mut tx, &state, me, id, recorder, made).await?;
    tx.commit().await?;
    Ok(Json(value))
}

/// `DELETE /v1/me/history/{id}/share?kind=view|claim`: that link stops for good.
pub async fn unshare(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Query(query): Query<Sharing>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let recorder = sharer(&mut tx, me, id).await?;
    match query.kind {
        Kind::View => {
            sqlx::query("DELETE FROM manual_shares WHERE history_id=$1 AND account_id=$2")
                .bind(id)
                .bind(me)
                .execute(&mut *tx)
                .await?;
        }
        Kind::Claim if recorder => {
            sqlx::query(
                "UPDATE manual_games SET claim_hash=NULL,claim_expires_at=NULL WHERE history_id=$1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
        }
        Kind::Claim => return Err(ApiError::forbidden()),
    }
    let value = sharing(&mut tx, &state, me, id, recorder, None).await?;
    tx.commit().await?;
    Ok(Json(value))
}

/// What a game recorded, for people outside it. Each game decides what its sheet
/// holds, so this knows no fields: numbers, flags and seat ids get through, and
/// text, which someone may have typed, does not. `codes` also lets through short
/// lowercase words, such as the name of a rule.
fn public_facts(value: &Value, seats: &[(String, String)], codes: bool) -> Option<Value> {
    let seat = |s: &str| seats.iter().any(|(id, _)| id == s);
    let word = |s: &str, more: fn(u8) -> bool| {
        s.len() <= 32 && s.starts_with(|c: char| c.is_ascii_lowercase()) && s.bytes().all(more)
    };
    match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => Some(value.clone()),
        Value::String(s) => (seat(s)
            || codes
                && word(s, |b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'
                }))
        .then(|| value.clone()),
        Value::Array(list) => Some(Value::Array(
            list.iter()
                .filter_map(|v| public_facts(v, seats, codes))
                .collect(),
        )),
        Value::Object(fields) => Some(Value::Object(
            fields
                .iter()
                .filter(|(k, _)| seat(k) || word(k, |b| b.is_ascii_alphanumeric() || b == b'_'))
                .filter_map(|(k, v)| Some((k.clone(), public_facts(v, seats, codes)?)))
                .collect(),
        )),
    }
}

pub(crate) enum ShareKey<'a> {
    View(&'a str),
    Preview(Uuid),
}

pub(crate) struct SharedSheet {
    pub sheet: Sheet,
    pub game_name: String,
    pub name: String,
    pub seat: Option<String>,
    pub rounds: Vec<Value>,
    ended_at: DateTime<Utc>,
    details: Option<Value>,
}

/// Apply the same visibility and naming rules before rendering either view.
pub(crate) async fn shared_sheet(
    state: &AppState,
    key: ShareKey<'_>,
) -> ApiResult<Option<SharedSheet>> {
    let (token, preview) = match key {
        ShareKey::View(token) => (Some(token), None),
        ShareKey::Preview(id) => (None, Some(id)),
    };
    let Some(row) = sqlx::query(
        "SELECT m.record,g.display_name,h.ended_at,a.name::text AS name,
                CASE WHEN m.recorder=s.account_id THEN m.recorder_seat ELSE c.seat_id END AS seat
         FROM manual_shares s JOIN manual_games m ON m.history_id=s.history_id
         JOIN history_games h ON h.id=s.history_id JOIN games g ON g.id=m.game_id
         JOIN accounts a ON a.id=s.account_id
         LEFT JOIN manual_seats c ON c.history_id=s.history_id AND c.account_id=s.account_id
         WHERE (s.token=$1 OR s.preview_id=$2) AND a.status='active'",
    )
    .bind(token)
    .bind(preview)
    .fetch_optional(&state.db)
    .await?
    else {
        return Ok(None);
    };
    let record: Value = row.get("record");
    let mut sheet = parse(&record)?;
    let name: String = row.get("name");
    let seat: Option<String> = row.get("seat");
    for (i, (id, shown)) in sheet.players.iter_mut().enumerate() {
        *shown = if seat.as_ref() == Some(id) {
            name.clone()
        } else {
            format!("Player {}", i + 1)
        };
    }
    let rounds = record["rounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| public_facts(r, &sheet.players, false))
        .collect::<Vec<_>>();
    Ok(Some(SharedSheet {
        game_name: row.get("display_name"),
        ended_at: row.get("ended_at"),
        details: record
            .get("details")
            .and_then(|d| public_facts(d, &sheet.players, true)),
        name,
        seat,
        sheet,
        rounds,
    }))
}

/// `POST /v1/manual-shares/open`: the scorecard behind a view-only link, for
/// anyone. As in a shared replay, the sharer is the only person named.
pub async fn open_share(
    State(state): State<AppState>,
    Json(body): Json<Open>,
) -> ApiResult<impl IntoResponse> {
    let invalid = || ApiError(StatusCode::NOT_FOUND, "share_link_invalid".into());
    if body.token.len() > 128 {
        return Err(invalid());
    }
    let shared = shared_sheet(&state, ShareKey::View(&body.token))
        .await?
        .ok_or_else(invalid)?;
    let players = shared
        .sheet
        .players
        .iter()
        .map(|(id, name)| json!({"seatId":id,"name":name}))
        .collect::<Vec<_>>();
    Ok((
        [
            ("cache-control", "no-store"),
            ("x-robots-tag", "noindex, nofollow, noarchive"),
        ],
        Json(json!({
            "game": shared.sheet.game, "game_name": shared.game_name,
            "ended_at": shared.ended_at, "score_order": shared.sheet.order,
            "shared_by": {"name":shared.name,"seat_id":shared.seat},
            "manual": {"players":players,"rounds":shared.rounds,"details":shared.details},
        })),
    ))
}

/// `DELETE /v1/me/history/{id}`: a player who claimed a seat takes the game out
/// of their history. Only manual games, and not the recorder's.
pub async fn unlink(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let recorder: Option<Uuid> =
        sqlx::query_scalar("SELECT recorder FROM manual_games WHERE history_id=$1 FOR UPDATE")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    match recorder {
        None => return Err(ApiError::not_found()),
        Some(r) if r == me => return Err(ApiError::conflict("manual_recorder")),
        _ => {}
    }
    let removed = sqlx::query("DELETE FROM manual_seats WHERE history_id=$1 AND account_id=$2")
        .bind(id)
        .bind(me)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed == 0 {
        return Err(ApiError::not_found());
    }
    rebuild(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(json!({"ok":true})))
}

/// Account deletion: the account's claims end, and its pending links stop working.
pub async fn forget(conn: &mut PgConnection, me: Uuid) -> ApiResult<()> {
    for query in [
        "DELETE FROM manual_shares WHERE account_id=$1",
        "UPDATE manual_games SET claim_hash=NULL,claim_expires_at=NULL WHERE recorder=$1",
        "DELETE FROM manual_seats WHERE account_id=$1",
        "DELETE FROM manual_seats WHERE account_id IS NULL AND history_id IN (SELECT history_id FROM manual_games WHERE recorder=$1)",
        "UPDATE manual_games SET recorder_seat=NULL WHERE recorder=$1",
    ] {
        sqlx::query(query).bind(me).execute(&mut *conn).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet(game: &str, scores: &[&[i64]]) -> Value {
        json!({"version":1,"kind":"manual","game":game,"id":"7f8c9b1e-3c41-4d2a-9b0a-5d0c3e2f1a00",
            "startedAt":"2026-12-01T18:00:00Z","finishedAt":"2026-12-01T19:00:00Z",
            "players":[{"seatId":"s1","name":"Ada"},{"seatId":"s2","name":"Bo"},{"seatId":"s3","name":"Cy"}],
            "rounds":scores.iter().map(|r| json!({"scores":{"s1":r[0],"s2":r[1],"s3":r[2]},"raw":{}})).collect::<Vec<_>>(),
            "result":{"winners":["s3"]}})
    }

    #[test]
    fn totals_and_places_follow_the_score_direction() {
        let low = parse(&sheet("skyjo", &[&[10, 5, 5], &[3, 4, 4]])).unwrap();
        assert_eq!(low.totals, vec![13, 9, 9]);
        assert_eq!(low.places, vec![3, 1, 1]);
        assert_eq!(low.winners(), vec!["s2", "s3"]);
        let high = parse(&sheet("flip7", &[&[100, 150, 50], &[120, 60, 0]])).unwrap();
        assert_eq!(high.places, vec![1, 2, 3]);
        assert_eq!(
            parse(&sheet("five-crowns", &[&[1, 2, 3]])).unwrap().game,
            "fivecrowns"
        );
    }

    #[test]
    fn rejects_bad_sheets() {
        let code = |v: Value| parse(&v).unwrap_err().1;
        assert_eq!(code(sheet("chess", &[&[1, 2, 3]])), "unknown_game");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["finishedAt"] = Value::Null;
        assert_eq!(code(v), "manual_game_unfinished");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["rounds"][0]["scores"]["s1"] = json!(1.5);
        assert_eq!(code(v), "invalid_manual_score");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["rounds"][0]["scores"]["s1"] = Value::Null;
        assert_eq!(code(v), "invalid_manual_score");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["rounds"][0]["scores"]["s9"] = json!(1);
        assert_eq!(code(v), "invalid_manual_score");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["players"][1]["name"] = json!("x".repeat(41));
        assert_eq!(code(v), "invalid_manual_name");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["rounds"] = json!(vec![json!({"scores":{"s1":1,"s2":1,"s3":1}}); 101]);
        assert_eq!(code(v), "manual_game_rounds");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["players"] = json!(
            (0..21)
                .map(|i| json!({"seatId":format!("s{i}"),"name":"P"}))
                .collect::<Vec<_>>()
        );
        assert_eq!(code(v), "manual_game_players");
        let mut v = sheet("skyjo", &[&[1, 2, 3]]);
        v["pad"] = json!("x".repeat(MAX_RECORD_BYTES));
        assert_eq!(code(v), "manual_game_too_large");
    }
}
