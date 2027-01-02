//! Private game history and the account activity feed. See
//! `docs/history.md` for the wire contract games implement.
use crate::{
    AppState,
    error::{ApiError, ApiResult},
};
use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::HeaderMap,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder, Row};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

pub const SCHEMA: u32 = 1;
const MAX_SEATS: usize = 8;
const MAX_METADATA_BYTES: usize = 16 * 1024;
const MAX_KEYS: usize = 16;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub schema: u32,
    #[serde(default)]
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: DateTime<Utc>,
    pub duration_secs: u64,
    pub moves: u64,
    pub end: String,
    pub rated: bool,
    #[serde(default)]
    pub pool: String,
    #[serde(default)]
    pub variant: String,
    pub rules_version: String,
    #[serde(default)]
    pub engine_build: String,
    #[serde(default)]
    pub score_order: Option<String>,
    pub seats: Vec<Seat>,
    #[serde(default)]
    pub metadata: Value,
    #[serde(default)]
    pub facets: Map<String, Value>,
    pub replay: ReplayRef,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Seat {
    pub seat: i32,
    #[serde(default)]
    pub account_id: Option<Uuid>,
    pub kind: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub bot: Option<Bot>,
    pub result: String,
    #[serde(default)]
    pub place: Option<i32>,
    pub end: String,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub scores: BTreeMap<String, f64>,
    #[serde(default)]
    pub side: Option<String>,
    #[serde(default)]
    pub facets: Map<String, Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Bot {
    pub strategy: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub difficulty: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplayRef {
    /// `None` only for rows derived from the match flow, where availability is unknown.
    pub available: Option<bool>,
    #[serde(default)]
    pub format: Option<u32>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub bytes: Option<u64>,
}

fn key_ok(key: &str) -> bool {
    (1..=32).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}
fn text_ok(value: &Option<String>, max: usize) -> bool {
    value
        .as_ref()
        .is_none_or(|v| v.chars().count() <= max && !v.chars().any(char::is_control))
}
fn facets_ok(facets: &Map<String, Value>) -> bool {
    facets.len() <= MAX_KEYS
        && facets.iter().all(|(k, v)| {
            key_ok(k)
                && match v {
                    Value::String(s) => s.chars().count() <= 64,
                    Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
                    Value::Bool(_) => true,
                    _ => false,
                }
        })
}

pub fn validate(report: &Report) -> ApiResult<()> {
    let bad = || ApiError::bad("invalid_history");
    let seats = report.seats.iter().map(|s| s.seat).collect::<BTreeSet<_>>();
    let abandoned = report.end == "abandoned";
    if report.schema != SCHEMA
        || !["completed", "abandoned"].contains(&report.end.as_str())
        || report.seats.is_empty()
        || report.seats.len() > MAX_SEATS
        || seats.len() != report.seats.len()
        || seats.iter().any(|s| *s < 0)
        || report.rules_version.is_empty()
        || report.rules_version.len() > 100
        || report.engine_build.len() > 200
        || report.pool.len() > 64
        || report.variant.len() > 64
        || report.duration_secs > 60 * 60 * 24 * 60
        || report.ended_at > Utc::now() + Duration::minutes(10)
        || report.started_at.is_some_and(|s| s > report.ended_at)
        || report
            .score_order
            .as_deref()
            .is_some_and(|o| o != "asc" && o != "desc")
        || !facets_ok(&report.facets)
        || !(report.metadata.is_null() || report.metadata.is_object())
        || serde_json::to_vec(&report.metadata).map_or(true, |v| v.len() > MAX_METADATA_BYTES)
        || report
            .replay
            .sha256
            .as_ref()
            .is_some_and(|h| h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()))
        || report.replay.available.is_none()
    {
        return Err(bad());
    }
    for seat in &report.seats {
        if !["full", "guest", "anonymous", "bot"].contains(&seat.kind.as_str())
            || !["win", "loss", "draw", "none"].contains(&seat.result.as_str())
            || !["completed", "forfeit", "opponent_forfeit", "abandoned"]
                .contains(&seat.end.as_str())
            || (seat.kind == "bot") != seat.bot.is_some()
            || (abandoned && (seat.result != "none" || seat.end == "completed"))
            || (!abandoned && seat.end == "abandoned")
            || seat
                .place
                .is_some_and(|p| p < 1 || p as usize > report.seats.len())
            || seat.score.is_some_and(|s| !s.is_finite())
            || seat.scores.len() > MAX_KEYS
            || seat
                .scores
                .iter()
                .any(|(k, v)| !key_ok(k) || !v.is_finite())
            || !facets_ok(&seat.facets)
            || !text_ok(&seat.display_name, 64)
            || !text_ok(&seat.side, 32)
            || seat.bot.as_ref().is_some_and(|b| {
                b.strategy.is_empty()
                    || !text_ok(&Some(b.strategy.clone()), 64)
                    || !text_ok(&b.version, 32)
                    || !text_ok(&b.difficulty, 32)
            })
        {
            return Err(bad());
        }
    }
    Ok(())
}

/// Only active full accounts accumulate history. Guests and unknown accounts are
/// kept as unlinked seats; bot seats keep their account only if it is this game's bot.
async fn normalize(conn: &mut PgConnection, game: &str, report: &mut Report) -> ApiResult<()> {
    let mut humans = BTreeSet::new();
    for seat in &mut report.seats {
        let Some(id) = seat.account_id else {
            if seat.kind == "full" {
                seat.kind = "anonymous".into();
            }
            continue;
        };
        let row = sqlx::query("SELECT a.kind,a.status,EXISTS(SELECT 1 FROM bot_profiles b WHERE b.account_id=a.id AND b.game_id=$2) AS game_bot FROM accounts a WHERE a.id=$1")
            .bind(id).bind(game).fetch_optional(&mut *conn).await?;
        let (kind, status, game_bot) = row
            .map(|r| {
                (
                    r.get::<String, _>("kind"),
                    r.get::<String, _>("status"),
                    r.get::<bool, _>("game_bot"),
                )
            })
            .unwrap_or_default();
        let keep = match seat.kind.as_str() {
            "bot" => kind == "bot" && game_bot,
            "full" => kind == "full" && status != "deleted",
            _ => false,
        };
        if !keep {
            seat.account_id = None;
            if seat.kind == "full" {
                seat.kind = if kind == "guest" {
                    "guest"
                } else {
                    "anonymous"
                }
                .into();
            }
        } else if seat.kind == "full" && !humans.insert(id) {
            return Err(ApiError::bad("duplicate_human_seat"));
        }
    }
    Ok(())
}

pub async fn activity(
    conn: &mut PgConnection,
    account: Uuid,
    kind: &str,
    other: Option<Uuid>,
    game: Option<&str>,
    payload: Value,
) -> ApiResult<()> {
    sqlx::query("INSERT INTO activity(account_id,kind,other_account,game_id,payload) SELECT $1,$2,$3,$4,$5 WHERE EXISTS(SELECT 1 FROM accounts WHERE id=$1 AND kind IN ('full','guest'))")
        .bind(account).bind(kind).bind(other).bind(game).bind(payload).execute(conn).await?;
    Ok(())
}

/// Records the outcome of a sign-in flow that attached a new method.
pub async fn method_activity(
    conn: &mut PgConnection,
    account: Uuid,
    op: &str,
    method: &str,
) -> ApiResult<()> {
    let kind = match op {
        "link" | "recover" => "sign_in_method_added",
        "upgrade" => "account_saved",
        "claim" => "skyjo_claimed",
        _ => return Ok(()),
    };
    activity(conn, account, kind, None, None, json!({"method":method})).await
}

pub(crate) async fn insert(
    conn: &mut PgConnection,
    game: &str,
    local: Uuid,
    report: &Report,
    source: &str,
    hash: Option<Vec<u8>>,
    existing: Option<Uuid>,
) -> ApiResult<Uuid> {
    let match_id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM matches WHERE game_id=$1 AND local_ref=$2")
            .bind(game)
            .bind(local)
            .fetch_optional(&mut *conn)
            .await?;
    let replay =
        serde_json::to_value(&report.replay).map_err(|_| ApiError::bad("invalid_history"))?;
    let metadata = if report.metadata.is_null() {
        json!({})
    } else {
        report.metadata.clone()
    };
    let id = existing.unwrap_or_else(Uuid::new_v4);
    if existing.is_some() {
        sqlx::query("DELETE FROM history_players WHERE history_id=$1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM history_entries WHERE history_id=$1")
            .bind(id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("UPDATE history_games SET match_id=$2,source=$3,started_at=$4,ended_at=$5,duration_secs=$6,moves=$7,end_kind=$8,rated=$9,pool=$10,variant=$11,rules_version=$12,engine_build=$13,score_order=$14,replay=$15,metadata=$16,report_sha256=$17,received_at=now() WHERE id=$1")
            .bind(id).bind(match_id).bind(source).bind(report.started_at).bind(report.ended_at)
            .bind(report.duration_secs as i64).bind(report.moves as i64).bind(&report.end).bind(report.rated)
            .bind(&report.pool).bind(&report.variant).bind(&report.rules_version).bind(&report.engine_build)
            .bind(&report.score_order).bind(&replay).bind(&metadata).bind(&hash).execute(&mut *conn).await?;
    } else {
        sqlx::query("INSERT INTO history_games(id,game_id,local_ref,match_id,source,started_at,ended_at,duration_secs,moves,end_kind,rated,pool,variant,rules_version,engine_build,score_order,replay,metadata,report_sha256) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19)")
            .bind(id).bind(game).bind(local).bind(match_id).bind(source).bind(report.started_at).bind(report.ended_at)
            .bind(report.duration_secs as i64).bind(report.moves as i64).bind(&report.end).bind(report.rated)
            .bind(&report.pool).bind(&report.variant).bind(&report.rules_version).bind(&report.engine_build)
            .bind(&report.score_order).bind(&replay).bind(&metadata).bind(&hash).execute(&mut *conn).await?;
    }
    for seat in &report.seats {
        let bot = seat.bot.as_ref();
        sqlx::query("INSERT INTO history_players(history_id,seat,account_id,kind,display_name,bot_strategy,bot_version,bot_difficulty,place,result,end_kind,score,scores,side) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)")
            .bind(id).bind(seat.seat).bind(seat.account_id).bind(&seat.kind).bind(&seat.display_name)
            .bind(bot.map(|b| &b.strategy)).bind(bot.and_then(|b| b.version.as_ref())).bind(bot.and_then(|b| b.difficulty.as_ref()))
            .bind(seat.place).bind(&seat.result).bind(&seat.end).bind(seat.score).bind(json!(seat.scores)).bind(&seat.side)
            .execute(&mut *conn).await?;
    }
    for me in report
        .seats
        .iter()
        .filter(|s| s.kind == "full" && s.account_id.is_some())
    {
        let account = me.account_id.expect("filtered");
        let others = report
            .seats
            .iter()
            .filter(|s| s.seat != me.seat)
            .collect::<Vec<_>>();
        let opponents = others
            .iter()
            .filter_map(|s| s.account_id)
            .collect::<Vec<_>>();
        let strategies = others
            .iter()
            .filter_map(|s| s.bot.as_ref().map(|b| b.strategy.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let difficulties = others
            .iter()
            .filter_map(|s| s.bot.as_ref().and_then(|b| b.difficulty.clone()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut facets = report.facets.clone();
        facets.extend(me.facets.clone());
        if let Some(side) = &me.side {
            facets.entry("side").or_insert(json!(side));
        }
        sqlx::query("INSERT INTO history_entries(account_id,history_id,game_id,seat,ended_at,result,end_kind,place,score,scores,rated,duration_secs,opponents,bot_strategies,bot_difficulties,has_bot,has_human,facets) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18)")
            .bind(account).bind(id).bind(game).bind(me.seat).bind(report.ended_at).bind(&me.result).bind(&me.end)
            .bind(me.place).bind(me.score).bind(json!(me.scores)).bind(report.rated).bind(report.duration_secs as i64)
            .bind(&opponents).bind(&strategies).bind(&difficulties)
            .bind(others.iter().any(|s| s.kind == "bot")).bind(others.iter().any(|s| s.kind != "bot"))
            .bind(Value::Object(facets)).execute(&mut *conn).await?;
        sqlx::query("INSERT INTO activity(account_id,kind,game_id,history_id,payload) VALUES($1,'game_finished',$2,$3,$4) ON CONFLICT(account_id,history_id) WHERE kind='game_finished' DO NOTHING")
            .bind(account).bind(game).bind(id)
            .bind(json!({"result":me.result,"end":me.end,"place":me.place,"seats":report.seats.len()}))
            .execute(&mut *conn).await?;
    }
    Ok(id)
}

/// `PUT /internal/v1/history/{local_ref}`: idempotent by `(game, local_ref)`.
pub async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(local): Path<Uuid>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let game = crate::matches::game(&state, &headers).await?;
    let mut parsed: Report =
        serde_json::from_value(body.clone()).map_err(|_| ApiError::bad("invalid_history"))?;
    validate(&parsed)?;
    let hash = crate::matches::canonical_hash(&body);
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,3))")
        .bind(format!("{game}:{local}"))
        .execute(&mut *tx)
        .await?;
    let existing = sqlx::query(
        "SELECT id,source,report_sha256 FROM history_games WHERE game_id=$1 AND local_ref=$2",
    )
    .bind(&game)
    .bind(local)
    .fetch_optional(&mut *tx)
    .await?;
    let mut reuse = None;
    if let Some(row) = existing {
        let source: String = row.get("source");
        if source == "manual" {
            return Err(ApiError::conflict("history_conflict"));
        }
        if source == "report" {
            return if row.get::<Option<Vec<u8>>, _>("report_sha256") == Some(hash) {
                Ok(Json(json!({"status":"duplicate"})))
            } else {
                Err(ApiError::conflict("history_conflict"))
            };
        }
        reuse = Some(row.get::<Uuid, _>("id"));
    }
    normalize(&mut tx, &game, &mut parsed).await?;
    // Games with no saved account are acknowledged but never stored.
    if !parsed
        .seats
        .iter()
        .any(|s| s.kind == "full" && s.account_id.is_some())
    {
        return Ok(Json(json!({"status":"ignored"})));
    }
    insert(&mut tx, &game, local, &parsed, "report", Some(hash), reuse).await?;
    tx.commit().await?;
    Ok(Json(json!({"status":"stored"})))
}

/// Called inside `matches::finalize` so games pinned to an older crate still
/// produce (metadata-free) history. A game's own report later replaces it.
pub async fn from_match(conn: &mut PgConnection, match_id: Uuid) -> ApiResult<()> {
    let m = sqlx::query("SELECT m.game_id,m.local_ref,m.pool,m.rules_version,m.open_payload,m.opened_at,r.payload,r.rated FROM matches m JOIN match_results r ON r.match_id=m.id WHERE m.id=$1")
        .bind(match_id).fetch_one(&mut *conn).await?;
    let game: String = m.get("game_id");
    let local: Uuid = m.get("local_ref");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,3))")
        .bind(format!("{game}:{local}"))
        .execute(&mut *conn)
        .await?;
    let linked =
        sqlx::query("UPDATE history_games SET match_id=$3 WHERE game_id=$1 AND local_ref=$2 AND source<>'manual'")
            .bind(&game)
            .bind(local)
            .bind(match_id)
            .execute(&mut *conn)
            .await?
            .rows_affected();
    if linked > 0 {
        return Ok(());
    }
    let payload: crate::matches::ResultPayload =
        serde_json::from_value(m.get("payload")).map_err(|_| ApiError::bad("invalid_result"))?;
    let pool: String = m.get("pool");
    let open: Value = m.get("open_payload");
    let players = sqlx::query("SELECT p.seat,p.account_id,p.bot_at_open,a.kind,o.kind AS outcome,b.strategy,b.strategy_version FROM match_players p JOIN accounts a ON a.id=p.account_id LEFT JOIN match_seat_outcomes o ON o.match_id=p.match_id AND o.seat=p.seat LEFT JOIN bot_profiles b ON b.account_id=p.account_id WHERE p.match_id=$1 ORDER BY p.seat")
        .bind(match_id).fetch_all(&mut *conn).await?;
    let forfeited = |o: &Option<String>| o.as_deref().is_some_and(|k| k != "finished");
    let any_forfeit = players
        .iter()
        .any(|p| forfeited(&p.get::<Option<String>, _>("outcome")));
    let tied_first = payload.placements.iter().filter(|p| p.place == 1).count() > 1;
    let won = payload.extra.get("won").and_then(Value::as_bool);
    let seats = players
        .iter()
        .map(|p| {
            let seat: i32 = p.get("seat");
            let place = payload
                .placements
                .iter()
                .find(|x| x.seat == seat)
                .map(|x| x.place);
            let bot = p.get::<bool, _>("bot_at_open");
            let kind: String = p.get("kind");
            let result = if pool == "pandemic:coop" {
                if won == Some(true) { "win" } else { "loss" }
            } else if place == Some(1) {
                if tied_first { "draw" } else { "win" }
            } else {
                "loss"
            };
            let outcome: Option<String> = p.get("outcome");
            Seat {
                seat,
                account_id: Some(p.get("account_id")),
                kind: if bot {
                    "bot".into()
                } else if kind == "full" {
                    "full".into()
                } else {
                    "guest".into()
                },
                display_name: None,
                bot: bot.then(|| Bot {
                    strategy: p
                        .get::<Option<String>, _>("strategy")
                        .unwrap_or_else(|| "bot".into()),
                    version: p.get("strategy_version"),
                    difficulty: None,
                }),
                result: result.into(),
                place: (pool != "pandemic:coop").then_some(place).flatten(),
                end: if forfeited(&outcome) {
                    "forfeit"
                } else if any_forfeit {
                    "opponent_forfeit"
                } else {
                    "completed"
                }
                .into(),
                score: None,
                scores: BTreeMap::new(),
                side: None,
                facets: Map::new(),
            }
        })
        .collect();
    let mut report = Report {
        schema: SCHEMA,
        started_at: Some(m.get("opened_at")),
        ended_at: payload.ended_at,
        duration_secs: payload.duration_secs,
        moves: payload.moves,
        end: "completed".into(),
        rated: m.get("rated"),
        pool,
        variant: open
            .get("variant")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        rules_version: m.get("rules_version"),
        engine_build: String::new(),
        score_order: None,
        seats,
        metadata: json!({}),
        facets: Map::new(),
        replay: ReplayRef {
            available: None,
            format: None,
            sha256: None,
            bytes: None,
        },
    };
    normalize(&mut *conn, &game, &mut report).await?;
    if !report
        .seats
        .iter()
        .any(|s| s.kind == "full" && s.account_id.is_some())
    {
        return Ok(());
    }
    insert(conn, &game, local, &report, "match", None, None).await?;
    Ok(())
}

fn params(query: Option<String>) -> Vec<(String, String)> {
    url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
        .into_owned()
        .collect()
}
fn all<'a>(params: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    params
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}
fn one<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}
fn parse<T: std::str::FromStr>(value: Option<&str>) -> ApiResult<Option<T>> {
    value
        .map(|v| v.parse().map_err(|_| ApiError::bad("invalid_filter")))
        .transpose()
}
fn limit(params: &[(String, String)]) -> ApiResult<i64> {
    Ok(parse::<i64>(one(params, "limit"))?
        .unwrap_or(25)
        .clamp(1, 100))
}

#[derive(Serialize, Deserialize)]
struct Cursor {
    s: String,
    o: String,
    k: Value,
    id: Uuid,
}

fn player_names() -> &'static str {
    "(SELECT coalesce(jsonb_agg(jsonb_build_object('seat',p.seat,'kind',p.kind,'account_id',CASE WHEN a.status='deleted' THEN NULL ELSE p.account_id END,'name',CASE WHEN a.status='deleted' THEN 'Deleted player' WHEN a.id IS NOT NULL THEN a.name::text ELSE coalesce(p.display_name,CASE p.kind WHEN 'guest' THEN 'Guest' WHEN 'bot' THEN 'Bot' ELSE 'Anonymous' END) END,'bot_strategy',p.bot_strategy,'bot_difficulty',p.bot_difficulty,'result',p.result,'place',p.place,'end',p.end_kind,'score',p.score,'scores',p.scores,'side',p.side) ORDER BY p.seat),'[]'::jsonb) FROM history_players p LEFT JOIN accounts a ON a.id=p.account_id WHERE p.history_id=h.id)"
}

/// Manual games: who recorded them. `None` for verified games.
fn recorded_by(r: &sqlx::postgres::PgRow) -> Value {
    r.get::<Option<Uuid>, _>("recorder_id").map_or(
        Value::Null,
        |id| json!({"id":id,"name":r.get::<Option<String>,_>("recorder_name")}),
    )
}
const RECORDER: &str =
    "LEFT JOIN manual_games m ON m.history_id=h.id LEFT JOIN accounts ra ON ra.id=m.recorder";
const RECORDER_COLUMNS: &str = "h.source,ra.id AS recorder_id,CASE WHEN ra.status='deleted' THEN 'Deleted player' ELSE ra.name::text END AS recorder_name,EXISTS(SELECT 1 FROM manual_shares ms WHERE ms.history_id=h.id AND ms.account_id=e.account_id) AS manual_shared";

fn replay_url(origin: &str, local: Uuid, replay: &Value) -> Option<String> {
    (replay.get("available").and_then(Value::as_bool) != Some(false))
        .then(|| format!("{origin}/replay/{local}"))
}

/// The game's page that shows a manual game's scorecard to its players.
fn scorecard_url(origin: &str, id: Uuid, source: &str) -> Option<String> {
    (source == "manual").then(|| format!("{origin}/scorecard/history/{id}"))
}

/// `GET /v1/me/history`: owner-only, server-side filtered, keyset paginated.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let params = params(query);
    let limit = limit(&params)?;
    let sort = one(&params, "sort").unwrap_or("ended_at");
    let column = match sort {
        "ended_at" => "e.ended_at",
        "duration" => "e.duration_secs",
        "score" => "e.score",
        _ => return Err(ApiError::bad("invalid_sort")),
    };
    let order = one(&params, "order").unwrap_or(if sort == "ended_at" { "desc" } else { "asc" });
    let (dir, cmp) = match order {
        "desc" => ("DESC", "<"),
        "asc" => ("ASC", ">"),
        _ => return Err(ApiError::bad("invalid_sort")),
    };
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "SELECT e.history_id,e.game_id,e.ended_at,e.result,e.end_kind,e.place,e.score,e.scores,e.rated,e.duration_secs,e.has_bot,e.facets,e.seat,e.review,h.local_ref,h.variant,h.score_order,h.replay,h.end_kind AS game_end,g.display_name,g.origin,{} AS players,{RECORDER_COLUMNS} FROM history_entries e JOIN history_games h ON h.id=e.history_id JOIN games g ON g.id=e.game_id {RECORDER} WHERE e.account_id=",
        player_names()
    ));
    q.push_bind(me);
    let games = all(&params, "game");
    if !games.is_empty() {
        q.push(" AND e.game_id=ANY(")
            .push_bind(games.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            .push(")");
    }
    if let Some(from) = parse::<DateTime<Utc>>(one(&params, "from"))? {
        q.push(" AND e.ended_at>=").push_bind(from);
    }
    if let Some(to) = parse::<DateTime<Utc>>(one(&params, "to"))? {
        q.push(" AND e.ended_at<").push_bind(to);
    }
    for (key, column) in [("result", "e.result"), ("end", "e.end_kind")] {
        let values = all(&params, key);
        if !values.is_empty() {
            q.push(format!(" AND {column}=ANY("))
                .push_bind(values.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .push(")");
        }
    }
    if let Some(rated) = parse::<bool>(one(&params, "rated"))? {
        q.push(" AND e.rated=").push_bind(rated);
    }
    match one(&params, "vs") {
        None | Some("any") => {}
        Some("bot") => {
            q.push(" AND e.has_bot");
        }
        Some("human") => {
            q.push(" AND e.has_human");
        }
        Some(_) => return Err(ApiError::bad("invalid_filter")),
    }
    let opponents = all(&params, "opponent")
        .into_iter()
        .map(|v| {
            v.parse::<Uuid>()
                .map_err(|_| ApiError::bad("invalid_filter"))
        })
        .collect::<ApiResult<Vec<_>>>()?;
    if !opponents.is_empty() {
        q.push(" AND e.opponents && ").push_bind(opponents);
    }
    for (key, column) in [
        ("difficulty", "e.bot_difficulties"),
        ("bot_strategy", "e.bot_strategies"),
    ] {
        let values = all(&params, key);
        if !values.is_empty() {
            q.push(format!(" AND {column} && "))
                .push_bind(values.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        }
    }
    for (key, op) in [("score_min", ">="), ("score_max", "<=")] {
        if let Some(v) = parse::<f64>(one(&params, key))? {
            q.push(format!(" AND e.score{op}")).push_bind(v);
        }
    }
    for (key, op) in [("duration_min", ">="), ("duration_max", "<=")] {
        if let Some(v) = parse::<i64>(one(&params, key))? {
            q.push(format!(" AND e.duration_secs{op}")).push_bind(v);
        }
    }
    if let Some(place) = parse::<i32>(one(&params, "place"))? {
        q.push(" AND e.place=").push_bind(place);
    }
    for (k, v) in &params {
        if let Some(key) = k.strip_prefix("f.") {
            if !key_ok(key) || v.len() > 64 {
                return Err(ApiError::bad("invalid_filter"));
            }
            let mut candidates = vec![json!({ key: v })];
            if let Ok(n) = v.parse::<i64>() {
                candidates.push(json!({ key: n }));
            } else if let Ok(n) = v.parse::<f64>() {
                candidates.push(json!({ key: n }));
            }
            if let Ok(b) = v.parse::<bool>() {
                candidates.push(json!({ key: b }));
            }
            q.push(" AND (");
            for (i, c) in candidates.into_iter().enumerate() {
                if i > 0 {
                    q.push(" OR ");
                }
                q.push("e.facets @> ").push_bind(c);
            }
            q.push(")");
        } else if let Some(rest) = k
            .strip_prefix("smin.")
            .map(|r| (r, ">="))
            .or_else(|| k.strip_prefix("smax.").map(|r| (r, "<=")))
        {
            let (key, op) = rest;
            let value: f64 = v.parse().map_err(|_| ApiError::bad("invalid_filter"))?;
            if !key_ok(key) {
                return Err(ApiError::bad("invalid_filter"));
            }
            q.push(" AND jsonb_typeof(e.scores->")
                .push_bind(key.to_string())
                .push(")='number' AND (e.scores->>")
                .push_bind(key.to_string())
                .push(format!(")::float8{op}"))
                .push_bind(value);
        }
    }
    if sort == "score" {
        q.push(" AND e.score IS NOT NULL");
    }
    if let Some(raw) = one(&params, "cursor") {
        let cursor: Cursor = URL_SAFE_NO_PAD
            .decode(raw)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| ApiError::bad("invalid_cursor"))?;
        if cursor.s != sort || cursor.o != order {
            return Err(ApiError::bad("invalid_cursor"));
        }
        q.push(format!(" AND ({column},e.history_id){cmp}("));
        match sort {
            "ended_at" => {
                let at: DateTime<Utc> = serde_json::from_value(cursor.k)
                    .map_err(|_| ApiError::bad("invalid_cursor"))?;
                q.push_bind(at);
            }
            "duration" => {
                q.push_bind(
                    cursor
                        .k
                        .as_i64()
                        .ok_or_else(|| ApiError::bad("invalid_cursor"))?,
                );
            }
            _ => {
                q.push_bind(
                    cursor
                        .k
                        .as_f64()
                        .ok_or_else(|| ApiError::bad("invalid_cursor"))?,
                );
            }
        }
        q.push(",").push_bind(cursor.id).push(")");
    }
    q.push(format!(
        " ORDER BY {column} {dir},e.history_id {dir} LIMIT "
    ))
    .push_bind(limit + 1);
    let mut rows = q.build().fetch_all(&state.db).await?;
    let next = if rows.len() as i64 > limit {
        rows.truncate(limit as usize);
        let last = rows.last().expect("non-empty");
        let k = match sort {
            "ended_at" => json!(last.get::<DateTime<Utc>, _>("ended_at")),
            "duration" => json!(last.get::<i64, _>("duration_secs")),
            _ => json!(last.get::<Option<f64>, _>("score")),
        };
        let cursor = Cursor {
            s: sort.into(),
            o: order.into(),
            k,
            id: last.get("history_id"),
        };
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("cursor serializes")))
    } else {
        None
    };
    let items = rows
        .iter()
        .map(|r| {
            let local: Uuid = r.get("local_ref");
            let replay: Value = r.get("replay");
            json!({
                "id": r.get::<Uuid,_>("history_id"), "game": r.get::<String,_>("game_id"),
                "review": r.get::<Option<Value>,_>("review"),
                "game_name": r.get::<String,_>("display_name"), "local_ref": local,
                "ended_at": r.get::<DateTime<Utc>,_>("ended_at"), "result": r.get::<String,_>("result"),
                "end": r.get::<String,_>("end_kind"), "game_end": r.get::<String,_>("game_end"),
                "place": r.get::<Option<i32>,_>("place"), "score": r.get::<Option<f64>,_>("score"),
                "scores": r.get::<Value,_>("scores"), "score_order": r.get::<Option<String>,_>("score_order"),
                "rated": r.get::<bool,_>("rated"), "duration_secs": r.get::<i64,_>("duration_secs"),
                "variant": r.get::<String,_>("variant"), "facets": r.get::<Value,_>("facets"),
                "seat": r.get::<i32,_>("seat"), "players": r.get::<Value,_>("players"),
                "replay_url": replay_url(&r.get::<String,_>("origin"), local, &replay),
                "replay": replay,
                "source": r.get::<String,_>("source"), "recorded_by": recorded_by(r),
                "scorecard_url": scorecard_url(&r.get::<String,_>("origin"), r.get("history_id"), &r.get::<String,_>("source")),
                "scorecard_shared": r.get::<bool,_>("manual_shared"),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"items":items,"next_cursor":next})))
}

/// `GET /v1/me/history/{id}`: 404 unless the caller has an entry for it.
pub async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let r = sqlx::query(&format!("SELECT h.*,e.seat,e.review,g.display_name,g.origin,{} AS players,{RECORDER_COLUMNS},m.record AS manual_record FROM history_entries e JOIN history_games h ON h.id=e.history_id JOIN games g ON g.id=h.game_id {RECORDER} WHERE e.account_id=$1 AND e.history_id=$2", player_names()))
        .bind(me).bind(id).fetch_optional(&state.db).await?.ok_or_else(ApiError::not_found)?;
    let local: Uuid = r.get("local_ref");
    let replay: Value = r.get("replay");
    Ok(Json(json!({
        "id": id, "game": r.get::<String,_>("game_id"), "game_name": r.get::<String,_>("display_name"),
        "local_ref": local, "started_at": r.get::<Option<DateTime<Utc>>,_>("started_at"),
        "review": r.get::<Option<Value>,_>("review"),
        "ended_at": r.get::<DateTime<Utc>,_>("ended_at"), "duration_secs": r.get::<i64,_>("duration_secs"),
        "moves": r.get::<i64,_>("moves"), "end": r.get::<String,_>("end_kind"), "rated": r.get::<bool,_>("rated"),
        "pool": r.get::<String,_>("pool"), "variant": r.get::<String,_>("variant"),
        "rules_version": r.get::<String,_>("rules_version"), "engine_build": r.get::<String,_>("engine_build"),
        "score_order": r.get::<Option<String>,_>("score_order"), "metadata": r.get::<Value,_>("metadata"),
        "seat": r.get::<i32,_>("seat"), "players": r.get::<Value,_>("players"),
        "replay_url": replay_url(&r.get::<String,_>("origin"), local, &replay), "replay": replay,
        "source": r.get::<String,_>("source"), "recorded_by": recorded_by(&r),
        "scorecard_url": scorecard_url(&r.get::<String,_>("origin"), id, &r.get::<String,_>("source")),
        "scorecard_shared": r.get::<bool,_>("manual_shared"),
        "manual": r.get::<Option<Value>,_>("manual_record").map(|record| json!({
            "players": record.get("players"), "rounds": record.get("rounds"), "details": record.get("details"),
        })),
    })))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    seat: i32,
    version: String,
    decisions: i32,
    rating: i32,
    lower: i32,
    upper: i32,
}

/// Private, unverified browser estimates. One per saved seat, including bots' opponents.
pub async fn save_review(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((game, local)): Path<(String, Uuid)>,
    Json(review): Json<Review>,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    if !(1..=64).contains(&review.version.len())
        || !review
            .version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || !(1..=1_000_000).contains(&review.decisions)
        || review.lower < -10000
        || review.upper > 10000
        || !(review.lower..=review.upper).contains(&review.rating)
    {
        return Err(ApiError::bad("invalid_review"));
    }
    let updated = sqlx::query(
        "UPDATE history_entries e SET review=$5 FROM history_games h
         WHERE e.history_id=h.id AND e.account_id=$1 AND h.game_id=$2 AND h.local_ref=$3
           AND e.seat=$4 AND h.source='report' AND h.end_kind='completed'
           AND e.end_kind IN ('completed','opponent_forfeit')",
    )
    .bind(me)
    .bind(game)
    .bind(local)
    .bind(review.seat)
    .bind(json!(review))
    .execute(&state.db)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({})))
}

/// `GET /v1/me/history/filters`: values present in the caller's own history.
pub async fn filters(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let games: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',e.game_id,'name',g.display_name,'count',count(*)) FROM history_entries e JOIN games g ON g.id=e.game_id WHERE e.account_id=$1 GROUP BY e.game_id,g.display_name ORDER BY g.display_name")
        .bind(me).fetch_all(&state.db).await?;
    let opponents: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',a.id,'name',a.name::text,'bot',a.kind='bot','count',count(*)) FROM history_entries e CROSS JOIN LATERAL unnest(e.opponents) o(id) JOIN accounts a ON a.id=o.id WHERE e.account_id=$1 AND a.status<>'deleted' GROUP BY a.id ORDER BY count(*) DESC,a.name LIMIT 200")
        .bind(me).fetch_all(&state.db).await?;
    let difficulties: Vec<String> = sqlx::query_scalar("SELECT DISTINCT d FROM history_entries e CROSS JOIN LATERAL unnest(e.bot_difficulties) d WHERE e.account_id=$1 ORDER BY d")
        .bind(me).fetch_all(&state.db).await?;
    let strategies: Vec<String> = sqlx::query_scalar("SELECT DISTINCT s FROM history_entries e CROSS JOIN LATERAL unnest(e.bot_strategies) s WHERE e.account_id=$1 ORDER BY s")
        .bind(me).fetch_all(&state.db).await?;
    let facets: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('game',e.game_id,'key',f.key,'values',jsonb_agg(DISTINCT f.value)) FROM history_entries e CROSS JOIN LATERAL jsonb_each(e.facets) f WHERE e.account_id=$1 GROUP BY e.game_id,f.key ORDER BY e.game_id,f.key")
        .bind(me).fetch_all(&state.db).await?;
    let scores: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('game',e.game_id,'keys',jsonb_agg(DISTINCT s.key)) FROM history_entries e CROSS JOIN LATERAL jsonb_object_keys(e.scores) s(key) WHERE e.account_id=$1 GROUP BY e.game_id")
        .bind(me).fetch_all(&state.db).await?;
    // Rank by play time, even when a review is saved weeks later. Limit before
    // looking up players, and keep the newest analyzer scale for each game.
    let rows = sqlx::query(&format!(
        "WITH recent AS (
            SELECT game_id, history_id, ended_at, seat, result, review,
                   first_value(review->>'version') OVER w AS version
            FROM history_entries WHERE account_id=$1 AND review IS NOT NULL
            WINDOW w AS (PARTITION BY game_id ORDER BY ended_at DESC, history_id DESC)
         ), samples AS (
            SELECT *, row_number() OVER (PARTITION BY game_id ORDER BY ended_at DESC, history_id DESC) AS n
            FROM recent WHERE review->>'version'=version
         ) SELECT s.*, h.local_ref, h.replay, g.origin, {} AS players
           FROM samples s JOIN history_games h ON s.history_id=h.id JOIN games g ON s.game_id=g.id
           WHERE s.n <= 20 ORDER BY s.game_id, s.n", player_names()
    ))
    .bind(me)
    .fetch_all(&state.db)
    .await?;
    let mut series = BTreeMap::<String, (String, Vec<Value>)>::new();
    for row in rows {
        let review: Value = row.get("review");
        let players: Value = row.get("players");
        let seat: i32 = row.get("seat");
        let opponents: Vec<_> = players
            .as_array()
            .into_iter()
            .flatten()
            .filter(|player| player["seat"] != seat)
            .filter_map(|player| player["name"].as_str())
            .collect();
        let points = &mut series
            .entry(row.get("game_id"))
            .or_insert_with(|| (row.get("version"), Vec::new()))
            .1;
        points.push(json!({
            "id": row.get::<Uuid,_>("history_id"), "ended_at": row.get::<DateTime<Utc>,_>("ended_at"),
            "rating": review["rating"], "lower":review["lower"], "upper":review["upper"],
            "decisions":review["decisions"], "result":row.get::<String,_>("result"), "opponents":opponents,
            "replay_url":replay_url(&row.get::<String,_>("origin"),row.get("local_ref"),&row.get("replay"))
        }));
    }
    let trends: Vec<_> = series
        .into_iter()
        .map(|(game, (version, points))| {
            let ratings: Vec<_> = points.iter().map(|p| &p["rating"]).collect();
            json!({"game":game,"version":version,"ratings":ratings,"points":points})
        })
        .collect();
    Ok(Json(
        json!({"games":games,"opponents":opponents,"difficulties":difficulties,"bot_strategies":strategies,"facets":facets,"scores":scores,"trends":trends}),
    ))
}

/// `GET /v1/me/activity`: owner-only feed, newest first, cursor is the last id.
pub async fn feed(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> ApiResult<Json<Value>> {
    let me = crate::social::actor(&state, &headers).await?;
    let params = params(query);
    let limit = limit(&params)?;
    let before = parse::<i64>(one(&params, "cursor"))?.unwrap_or(i64::MAX);
    let kinds = all(&params, "kind")
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    let rows = sqlx::query("SELECT v.id,v.kind,v.other_account,v.game_id,v.history_id,v.payload,v.created_at,CASE WHEN a.status='deleted' THEN 'Deleted player' ELSE a.name::text END AS other_name,g.display_name AS game_name FROM activity v LEFT JOIN accounts a ON a.id=v.other_account LEFT JOIN games g ON g.id=v.game_id WHERE v.account_id=$1 AND v.id<$2 AND (cardinality($3::text[])=0 OR v.kind=ANY($3)) ORDER BY v.id DESC LIMIT $4")
        .bind(me).bind(before).bind(&kinds).bind(limit + 1).fetch_all(&state.db).await?;
    let more = rows.len() as i64 > limit;
    let items = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            json!({"id":r.get::<i64,_>("id"),"kind":r.get::<String,_>("kind"),
            "other":r.get::<Option<Uuid>,_>("other_account").map(|id|json!({"id":id,"name":r.get::<Option<String>,_>("other_name")})),
            "game":r.get::<Option<String>,_>("game_id"),"game_name":r.get::<Option<String>,_>("game_name"),
            "history_id":r.get::<Option<Uuid>,_>("history_id"),"payload":r.get::<Value,_>("payload"),
            "created_at":r.get::<DateTime<Utc>,_>("created_at")})
        })
        .collect::<Vec<_>>();
    let next = more
        .then(|| items.last().map(|i| i["id"].to_string()))
        .flatten();
    Ok(Json(json!({"items":items,"next_cursor":next})))
}

pub async fn export(conn: &mut PgConnection, me: Uuid) -> ApiResult<(Value, Value)> {
    let history: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('game',h.game_id,'local_ref',h.local_ref,'ended_at',h.ended_at,'result',e.result,'end',e.end_kind,'place',e.place,'score',e.score,'scores',e.scores,'rated',e.rated,'metadata',h.metadata,'source',h.source,'review',e.review) FROM history_entries e JOIN history_games h ON h.id=e.history_id WHERE e.account_id=$1 ORDER BY e.ended_at")
        .bind(me).fetch_all(&mut *conn).await?;
    let activity: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('kind',kind,'other_account',other_account,'game',game_id,'payload',payload,'created_at',created_at) FROM activity WHERE account_id=$1 ORDER BY id")
        .bind(me).fetch_all(&mut *conn).await?;
    Ok((json!(history), json!(activity)))
}

/// Account deletion: drop the owner's private rows and the name snapshot in
/// other players' history; seats stay as an anonymous reference.
pub async fn forget(conn: &mut PgConnection, me: Uuid) -> ApiResult<()> {
    crate::manual::forget(&mut *conn, me).await?;
    for query in [
        "DELETE FROM history_entries WHERE account_id=$1",
        "DELETE FROM activity WHERE account_id=$1",
        "UPDATE history_players SET display_name=NULL WHERE account_id=$1",
    ] {
        sqlx::query(query).bind(me).execute(&mut *conn).await?;
    }
    Ok(())
}
