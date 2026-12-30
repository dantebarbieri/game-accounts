//! Transactional persistence adapter. Call `apply` inside the result transaction.
//! Replay preserves event sequence numbers and historical fixed participants.
//!
//! Database gate: set `RATINGS_TEST_DATABASE_URL` (or `DATABASE_URL`) and run
//! `cargo test -p accounts-server --lib rating_store::tests::postgres_replay -- --ignored`.
//! The test creates/drops its own UUID-named schema; it never replaces the
//! database's public games/accounts fixtures and can run beside auth tests.
use crate::{
    error::{ApiError, ApiResult},
    matches::ResultPayload,
};
use chrono::{DateTime, Utc};
use game_ratings::{
    ALGORITHM_VERSION, GlickoRating, RankedPlayer, Score, TeamPlayer, WengLinRating,
    calibrate::{CalibrationFile, Model, ParameterKind},
    glicko_config, update_glicko, update_pandemic, update_weng_lin, weng_lin_config,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Row};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rating {
    r: f64,
    rd: f64,
    vol: Option<f64>,
    games: u64,
    last_rated_at: Option<DateTime<Utc>>,
}

impl Rating {
    fn prior(weng: bool) -> Self {
        Self {
            r: if weng { 25.0 } else { 1500.0 },
            rd: if weng { 25.0 / 3.0 } else { 350.0 },
            vol: (!weng).then_some(0.06),
            games: 0,
            last_rated_at: None,
        }
    }

    fn glicko(&self) -> GlickoRating {
        GlickoRating {
            r: self.r,
            rd: self.rd,
            volatility: self.vol.unwrap_or(0.06),
            games: self.games,
            last_rated_at: self.last_rated_at.map(|t| t.timestamp()),
        }
    }

    fn weng(&self) -> WengLinRating {
        WengLinRating {
            mu: self.r,
            sigma: self.rd,
            games: self.games,
            last_rated_at: self.last_rated_at.map(|t| t.timestamp()),
        }
    }

    fn from_glicko(r: GlickoRating) -> ApiResult<Self> {
        Ok(Self {
            r: r.r,
            rd: r.rd,
            vol: Some(r.volatility),
            games: r.games,
            last_rated_at: timestamp(r.last_rated_at)?,
        })
    }

    fn from_weng(r: WengLinRating) -> ApiResult<Self> {
        Ok(Self {
            r: r.mu,
            rd: r.sigma,
            vol: None,
            games: r.games,
            last_rated_at: timestamp(r.last_rated_at)?,
        })
    }
}

fn timestamp(value: Option<i64>) -> ApiResult<Option<DateTime<Utc>>> {
    value
        .map(|value| {
            DateTime::from_timestamp(value, 0).ok_or_else(|| ApiError::bad("invalid_rating_time"))
        })
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Opponent {
    difficulty: String,
    players: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Participant {
    account_id: Option<Uuid>,
    seat: Option<i32>,
    place: Option<i32>,
    fixed: bool,
    /// Present only on the fixed Pandemic virtual-opponent event row.
    opponent: Option<Opponent>,
    calibration_id: Option<Uuid>,
    before: Rating,
    after: Rating,
}

fn model(pool: &str) -> ApiResult<Model> {
    match pool {
        "stratego:1v1" | "fieldtactics:1v1" | "stratego:corr" | "fieldtactics:corr" => {
            Ok(Model::Glicko2)
        }
        "skyjo:ffa"
        | "fivecrowns:ffa"
        | "fivecrowns:janet-ffa"
        | "flip7:ffa"
        | "rage:ffa"
        | "sorry:ffa4-playout" => Ok(Model::WengLin),
        "pandemic:coop" => Ok(Model::Pandemic),
        _ => Err(ApiError::bad("unknown_rating_pool")),
    }
}

fn algorithm(model: Model) -> &'static str {
    if model == Model::WengLin {
        "weng_lin"
    } else {
        "glicko2"
    }
}

fn configuration(model: Model) -> Value {
    if model == Model::WengLin {
        weng_lin_config()
    } else if model == Model::Pandemic {
        json!({"glicko2":glicko_config(),"adapter":"team_mean_adjusted_opponent"})
    } else {
        glicko_config()
    }
}

async fn pool_lock(conn: &mut PgConnection, pool: &str) -> ApiResult<()> {
    // Must match matches::finalize. Transaction-scoped and reentrant.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,1))")
        .bind(pool)
        .execute(conn)
        .await?;
    Ok(())
}

fn rating_error(error: game_ratings::Error) -> ApiError {
    tracing::warn!(%error, "rating computation rejected");
    ApiError::bad("invalid_rating_input")
}

fn snapshot(value: Option<Value>) -> ApiResult<Option<Vec<Participant>>> {
    value
        .map(|value| {
            serde_json::from_value(value)
                .map_err(|_| ApiError::bad("invalid_fixed_rating_snapshot"))
        })
        .transpose()
}

fn fixed_before<'a>(
    snapshots: &'a [Participant],
    account: Option<Uuid>,
    seat: Option<i32>,
    opponent: Option<&Opponent>,
) -> ApiResult<&'a Participant> {
    let mut found = snapshots.iter().filter(|p| {
        p.fixed && p.account_id == account && p.seat == seat && p.opponent.as_ref() == opponent
    });
    let before = found
        .next()
        .ok_or_else(|| ApiError::bad("missing_fixed_rating_snapshot"))?;
    if found.next().is_some() || before.before != before.after {
        return Err(ApiError::bad("invalid_fixed_rating_snapshot"));
    }
    Ok(before)
}

fn calculate(pool: &str, players: &mut [Participant], result: &ResultPayload) -> ApiResult<()> {
    let model = model(pool)?;
    let end = result.ended_at.timestamp();
    let seats = players.iter().filter(|p| p.seat.is_some()).count();
    match model {
        Model::Glicko2 => {
            if seats != 2 || players.len() != 2 {
                return Err(ApiError::bad("glicko_requires_two_seats"));
            }
            let a = players[0]
                .place
                .ok_or_else(|| ApiError::bad("missing_placement"))?;
            let b = players[1]
                .place
                .ok_or_else(|| ApiError::bad("missing_placement"))?;
            let score = if a < b {
                Score::Win
            } else if a == b {
                Score::Draw
            } else {
                Score::Loss
            };
            let (a, b) = update_glicko(
                players[0].before.glicko(),
                players[1].before.glicko(),
                score,
                end,
                players[0].fixed,
                players[1].fixed,
            )
            .map_err(rating_error)?;
            if !players[0].fixed {
                players[0].after = Rating::from_glicko(a)?;
            }
            if !players[1].fixed {
                players[1].after = Rating::from_glicko(b)?;
            }
        }
        Model::WengLin => {
            if seats != players.len() || (pool == "sorry:ffa4-playout" && seats != 4) {
                return Err(ApiError::bad("invalid_ffa_seats"));
            }
            let ranked = players
                .iter()
                .map(|p| {
                    Ok(RankedPlayer {
                        rating: p.before.weng(),
                        place: usize::try_from(
                            p.place.ok_or_else(|| ApiError::bad("missing_placement"))?,
                        )
                        .map_err(|_| ApiError::bad("invalid_placement"))?,
                        fixed: p.fixed,
                    })
                })
                .collect::<ApiResult<Vec<_>>>()?;
            let next = update_weng_lin(&ranked, end).map_err(rating_error)?;
            for (p, next) in players.iter_mut().zip(next) {
                if !p.fixed {
                    p.after = Rating::from_weng(next)?;
                }
            }
        }
        Model::Pandemic => {
            if players.len() != seats + 1 || !(2..=6).contains(&seats) {
                return Err(ApiError::bad("invalid_pandemic_seats"));
            }
            let won = result
                .extra
                .get("won")
                .and_then(Value::as_bool)
                .ok_or_else(|| ApiError::bad("pandemic_requires_extra_won"))?;
            let team = players[..seats]
                .iter()
                .map(|p| TeamPlayer {
                    rating: p.before.glicko(),
                    fixed: p.fixed,
                })
                .collect::<Vec<_>>();
            let next = update_pandemic(&team, players[seats].before.glicko(), won, end)
                .map_err(rating_error)?;
            for (p, next) in players[..seats].iter_mut().zip(next) {
                if !p.fixed {
                    p.after = Rating::from_glicko(next)?;
                }
            }
        }
    }
    for player in players.iter_mut().filter(|p| !p.fixed) {
        player.after.last_rated_at = Some(
            player
                .before
                .last_rated_at
                .map_or(result.ended_at, |last| last.max(result.ended_at)),
        );
    }
    Ok(())
}

/// Caller owns the transaction; this method never commits. `fixed_snapshot` is
/// the original event's `players` JSON array when replaying. Pandemic payloads
/// use `extra: {"difficulty": "...", "won": true|false}`.
pub async fn apply(
    conn: &mut PgConnection,
    match_id: Uuid,
    pool: &str,
    result: &ResultPayload,
    fixed_snapshot: Option<Value>,
) -> ApiResult<()> {
    let kind = model(pool)?;
    pool_lock(conn, pool).await?;
    let replay = fixed_snapshot.is_some();
    let snapshots = snapshot(fixed_snapshot)?;
    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM rating_events WHERE match_id=$1)")
            .bind(match_id)
            .fetch_one(&mut *conn)
            .await?;
    if existing && !replay {
        return Ok(());
    }
    let actual_pool: String = sqlx::query_scalar("SELECT pool FROM matches WHERE id=$1")
        .bind(match_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if actual_pool != pool {
        return Err(ApiError::bad("rating_pool_mismatch"));
    }
    let placements = result
        .placements
        .iter()
        .map(|p| (p.seat, p.place))
        .collect::<BTreeMap<_, _>>();
    if placements.len() != result.placements.len() {
        return Err(ApiError::bad("duplicate_rating_placement"));
    }
    let rows = sqlx::query(
        "SELECT p.seat,p.account_id,p.bot_at_open,p.rated,r.algo,r.r,r.rd,r.vol,r.games,r.last_rated_at,r.fixed,r.calibration_id \
         FROM match_players p LEFT JOIN ratings r ON r.account_id=p.account_id AND r.pool=$2 \
         WHERE p.match_id=$1 ORDER BY p.seat"
    ).bind(match_id).bind(pool).fetch_all(&mut *conn).await?;
    if placements.len() != rows.len()
        || rows
            .iter()
            .any(|r| !placements.contains_key(&r.get::<i32, _>("seat")))
    {
        return Err(ApiError::bad("missing_rating_placement"));
    }
    let mut players = Vec::new();
    for row in rows {
        let account: Uuid = row.try_get("account_id")?;
        let seat: i32 = row.try_get("seat")?;
        let bot: bool = row.try_get("bot_at_open")?;
        let rated: bool = row.try_get("rated")?;
        if !bot && !rated {
            return Err(ApiError::bad("unrated_human_in_rating_event"));
        }
        let (before, calibration_id) = if bot && replay {
            let historical =
                fixed_before(snapshots.as_ref().unwrap(), Some(account), Some(seat), None)?;
            (historical.before.clone(), historical.calibration_id)
        } else if row.try_get::<Option<f64>, _>("r")?.is_some() {
            let fixed: bool = row.try_get("fixed")?;
            let algo: String = row.try_get("algo")?;
            if fixed != bot || algo != algorithm(kind) {
                return Err(ApiError::bad("rating_kind_mismatch"));
            }
            let games: i32 = row.try_get("games")?;
            let games = u64::try_from(games).map_err(|_| ApiError::bad("invalid_rating_games"))?;
            (
                Rating {
                    r: row.try_get("r")?,
                    rd: row.try_get("rd")?,
                    vol: row.try_get("vol")?,
                    games,
                    last_rated_at: row.try_get("last_rated_at")?,
                },
                row.try_get::<Option<Uuid>, _>("calibration_id")?,
            )
        } else if bot {
            return Err(ApiError::bad("bot_not_calibrated"));
        } else {
            (Rating::prior(kind == Model::WengLin), None)
        };
        players.push(Participant {
            account_id: Some(account),
            seat: Some(seat),
            place: placements.get(&seat).copied(),
            fixed: bot,
            opponent: None,
            calibration_id,
            after: before.clone(),
            before,
        });
    }
    if kind == Model::Pandemic {
        let difficulty = result
            .extra
            .get("difficulty")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::bad("pandemic_requires_extra_difficulty"))?;
        let opponent = Opponent {
            difficulty: difficulty.into(),
            players: i32::try_from(players.len())
                .map_err(|_| ApiError::bad("invalid_pandemic_seats"))?,
        };
        let (before, calibration_id) = if replay {
            let historical =
                fixed_before(snapshots.as_ref().unwrap(), None, None, Some(&opponent))?;
            (historical.before.clone(), historical.calibration_id)
        } else {
            let row = sqlx::query("SELECT r,rd,calibration_id FROM pandemic_opponents WHERE pool=$1 AND difficulty=$2 AND players=$3")
                .bind(pool).bind(difficulty).bind(opponent.players).fetch_optional(&mut *conn).await?
                .ok_or_else(||ApiError::bad("pandemic_opponent_not_calibrated"))?;
            (
                Rating {
                    r: row.try_get("r")?,
                    rd: row.try_get("rd")?,
                    vol: Some(0.06),
                    games: 0,
                    last_rated_at: None,
                },
                row.try_get::<Option<Uuid>, _>("calibration_id")?,
            )
        };
        players.push(Participant {
            account_id: None,
            seat: None,
            place: None,
            fixed: true,
            opponent: Some(opponent),
            calibration_id,
            after: before.clone(),
            before,
        });
    }
    if let Some(snapshots) = &snapshots
        && snapshots.iter().filter(|p| p.fixed).count()
            != players.iter().filter(|p| p.fixed).count()
    {
        return Err(ApiError::bad("unexpected_fixed_rating_snapshot"));
    }
    calculate(pool, &mut players, result)?;
    for p in players.iter().filter(|p| !p.fixed) {
        let r = &p.after;
        let games =
            i32::try_from(r.games).map_err(|_| ApiError::bad("rating_game_count_overflow"))?;
        let changed = sqlx::query(
            "INSERT INTO ratings(account_id,pool,algo,r,rd,vol,games,last_rated_at,fixed) VALUES($1,$2,$3,$4,$5,$6,$7,$8,false) \
             ON CONFLICT(account_id,pool) DO UPDATE SET algo=excluded.algo,r=excluded.r,rd=excluded.rd,vol=excluded.vol, \
             games=excluded.games,last_rated_at=excluded.last_rated_at WHERE NOT ratings.fixed"
        ).bind(p.account_id).bind(pool).bind(algorithm(kind)).bind(r.r).bind(r.rd).bind(r.vol)
            .bind(games).bind(r.last_rated_at).execute(&mut *conn).await?;
        if changed.rows_affected() != 1 {
            return Err(ApiError::conflict("fixed_rating_write_refused"));
        }
    }
    let players_json =
        serde_json::to_value(&players).map_err(|_| ApiError::bad("rating_serialization"))?;
    sqlx::query(
        "INSERT INTO rating_events(pool,match_id,algo,algo_version,config,players) VALUES($1,$2,$3,$4,$5,$6) \
         ON CONFLICT(match_id) DO UPDATE SET algo=excluded.algo,algo_version=excluded.algo_version,config=excluded.config,players=excluded.players"
    ).bind(pool).bind(match_id).bind(algorithm(kind)).bind(ALGORITHM_VERSION)
        .bind(configuration(kind)).bind(players_json).execute(&mut *conn).await?;
    Ok(())
}

/// Holds every selected pool lock before taking the replay snapshot, changing a
/// void, deleting derived human rows or publishing any replayed ratings.
pub async fn recompute(
    db: &PgPool,
    pool: Option<String>,
    void: Option<(Uuid, String)>,
    actor: Option<Uuid>,
) -> ApiResult<()> {
    recompute_inner(db, pool, void, actor, false)
        .await
        .map(|_| ())
}

/// One transaction voids historical bot matches and replays every affected
/// human rating under the same pool locks used by live finalization.
pub async fn void_bot_matches(db: &PgPool) -> ApiResult<u64> {
    recompute_inner(db, None, None, None, true).await
}

async fn recompute_inner(
    db: &PgPool,
    pool: Option<String>,
    void: Option<(Uuid, String)>,
    actor: Option<Uuid>,
    void_bots: bool,
) -> ApiResult<u64> {
    let mut selected = BTreeSet::new();
    if let Some(pool) = pool {
        model(&pool)?;
        selected.insert(pool);
    }
    if let Some((id, reason)) = &void {
        if reason.trim().is_empty() {
            return Err(ApiError::bad("void_requires_reason"));
        }
        let pool: String = sqlx::query_scalar("SELECT pool FROM matches WHERE id=$1")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or_else(ApiError::not_found)?;
        if !selected.is_empty() && !selected.contains(&pool) {
            return Err(ApiError::bad("void_pool_mismatch"));
        }
        selected.insert(pool);
    }
    if selected.is_empty() {
        selected.extend(sqlx::query_scalar::<_,String>(
            "SELECT pool FROM rating_events UNION SELECT pool FROM ratings WHERE NOT fixed ORDER BY pool"
        ).fetch_all(db).await?);
    }
    let mut tx = db.begin().await?;
    for pool in &selected {
        pool_lock(&mut tx, pool).await?;
    }
    let mut voided = 0;
    if void_bots {
        let ids = sqlx::query_scalar::<_, Uuid>(
            "SELECT m.id FROM matches m JOIN rating_events e ON e.match_id=m.id \
             WHERE m.pool=ANY($1) AND m.status<>'void' \
             AND EXISTS(SELECT 1 FROM match_players p WHERE p.match_id=m.id AND p.bot_at_open) \
             ORDER BY m.id FOR UPDATE OF m",
        )
        .bind(selected.iter().cloned().collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        voided = ids.len() as u64;
        sqlx::query("UPDATE matches SET status='void',void_reason='bot_present',open_eligibility=$2 WHERE id=ANY($1)")
            .bind(&ids)
            .bind(json!({"rated_at_open":false,"eligible":false,"reasons":["bot_present"]}))
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE match_results SET rated=false,eligibility=$2 WHERE match_id=ANY($1)")
            .bind(&ids)
            .bind(json!({"eligible":false,"reasons":["bot_present"]}))
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE match_players SET rated=false WHERE match_id=ANY($1)")
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
    }
    if let Some((id, reason)) = &void {
        sqlx::query("UPDATE matches SET status='void',void_reason=$2 WHERE id=$1")
            .bind(id)
            .bind(reason)
            .execute(&mut *tx)
            .await?;
    }
    for pool in &selected {
        let kind = model(pool)?;
        let events = sqlx::query(
            "SELECT e.match_id,e.algo,e.algo_version,e.config,e.players,r.payload \
             FROM rating_events e JOIN matches m ON m.id=e.match_id JOIN match_results r ON r.match_id=e.match_id \
             WHERE e.pool=$1 AND m.status<>'void' ORDER BY e.seq"
        ).bind(pool).fetch_all(&mut *tx).await?;
        for event in &events {
            if event.try_get::<String, _>("algo_version")? != ALGORITHM_VERSION
                || event.try_get::<String, _>("algo")? != algorithm(kind)
                || event.try_get::<Value, _>("config")? != configuration(kind)
            {
                return Err(ApiError::bad("unsupported_historical_rating_configuration"));
            }
        }
        sqlx::query("DELETE FROM ratings WHERE pool=$1 AND NOT fixed")
            .bind(pool)
            .execute(&mut *tx)
            .await?;
        for event in events {
            let result: ResultPayload = serde_json::from_value(event.try_get("payload")?)
                .map_err(|_| ApiError::bad("invalid_historical_result"))?;
            apply(
                &mut tx,
                event.try_get("match_id")?,
                pool,
                &result,
                Some(event.try_get("players")?),
            )
            .await?;
        }
    }
    crate::admin::audit(
        &mut tx,
        actor,
        if void_bots {
            "void_bot_matches"
        } else if void.is_some() {
            "void_match"
        } else {
            "recompute"
        },
        &void
            .as_ref()
            .map(|(id, _)| id.to_string())
            .unwrap_or_else(|| selected.iter().cloned().collect::<Vec<_>>().join(",")),
        json!({"pools":selected,"void":void,"bot_matches_voided":voided}),
    )
    .await?;
    tx.commit().await?;
    Ok(voided)
}

fn game_id(pool: &str) -> ApiResult<&'static str> {
    match pool.split(':').next().unwrap_or("") {
        "stratego" | "fieldtactics" => Ok("stratego"),
        "skyjo" => Ok("skyjo"),
        "fivecrowns" => Ok("fivecrowns"),
        "flip7" => Ok("flip7"),
        "rage" => Ok("rage"),
        "sorry" => Ok("sorry"),
        "pandemic" => Ok("pandemic"),
        _ => Err(ApiError::bad("unknown_rating_pool")),
    }
}

/// Fail-closed deployment binding: import requires
/// ACCOUNTS_ENGINE_BUILD_<GAME> and ACCOUNTS_RULES_VERSION_<GAME> environment
/// variables (GAME is the upper-case game ID, such as SKYJO or FIVECROWNS). Opponent parameter IDs are
/// `<difficulty>:<players>`; bot parameter IDs are manifest strategy IDs.
pub async fn import_calibration(db: &PgPool, value: Value) -> ApiResult<()> {
    let file: CalibrationFile = serde_json::from_value(value.clone())
        .map_err(|_| ApiError::bad("invalid_calibration_format"))?;
    let game = game_id(&file.pool)?;
    let suffix = game.to_ascii_uppercase();
    let engine = std::env::var(format!("ACCOUNTS_ENGINE_BUILD_{suffix}"))
        .map_err(|_| ApiError::bad("deployed_engine_build_not_configured"))?;
    let rules = std::env::var(format!("ACCOUNTS_RULES_VERSION_{suffix}"))
        .map_err(|_| ApiError::bad("deployed_rules_version_not_configured"))?;
    game_ratings::calibrate::validate_import(&file, &engine, &rules).map_err(rating_error)?;
    let games = i32::try_from(file.fitting_games)
        .map_err(|_| ApiError::bad("calibration_game_count_overflow"))?;
    let mut tx = db.begin().await?;
    pool_lock(&mut tx, &file.pool).await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO calibrations(id,pool,run_at,games,seeds,engine_build,results,status) VALUES($1,$2,now(),$3,$4,$5,$6,'imported')")
        .bind(id).bind(&file.pool).bind(games).bind(json!(file.seeds)).bind(&file.engine_build)
        .bind(value).execute(&mut *tx).await?;
    for estimate in &file.fit.estimates {
        if estimate.kind == ParameterKind::Bot {
            let account: Uuid = sqlx::query_scalar(
                "SELECT b.account_id FROM bot_profiles b JOIN accounts a ON a.id=b.account_id \
                 WHERE b.game_id=$1 AND b.strategy=$2 AND a.kind='bot' AND a.status='active'",
            )
            .bind(game)
            .bind(&estimate.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| ApiError::bad("calibration_bot_not_synced"))?;
            let result = sqlx::query(
                "INSERT INTO ratings(account_id,pool,algo,r,rd,vol,fixed,calibration_id) VALUES($1,$2,$3,$4,$5,$6,true,$7) \
                 ON CONFLICT(account_id,pool) DO UPDATE SET algo=excluded.algo,r=excluded.r,rd=excluded.rd,vol=excluded.vol, \
                 calibration_id=excluded.calibration_id WHERE ratings.fixed"
            ).bind(account).bind(&file.pool).bind(algorithm(file.spec.model))
                .bind(estimate.latent).bind(estimate.fixed_uncertainty)
                .bind((file.spec.model != Model::WengLin).then_some(0.06)).bind(id)
                .execute(&mut *tx).await?;
            if result.rows_affected() != 1 {
                return Err(ApiError::conflict("calibration_human_rating_refused"));
            }
        } else {
            let (difficulty, players) = estimate
                .id
                .rsplit_once(':')
                .ok_or_else(|| ApiError::bad("opponent_id_requires_difficulty_and_players"))?;
            let players: i32 = players
                .parse()
                .map_err(|_| ApiError::bad("invalid_opponent_players"))?;
            if difficulty.is_empty() || !(2..=6).contains(&players) {
                return Err(ApiError::bad("invalid_opponent_configuration"));
            }
            sqlx::query(
                "INSERT INTO pandemic_opponents(pool,difficulty,players,r,rd,calibration_id) VALUES($1,$2,$3,$4,$5,$6) \
                 ON CONFLICT(pool,difficulty,players) DO UPDATE SET r=excluded.r,rd=excluded.rd,calibration_id=excluded.calibration_id"
            ).bind(&file.pool).bind(difficulty).bind(players).bind(estimate.latent)
                .bind(estimate.fixed_uncertainty).bind(id).execute(&mut *tx).await?;
        }
    }
    sqlx::query("UPDATE calibrations SET status='superseded' WHERE pool=$1 AND status='active'")
        .bind(&file.pool)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE calibrations SET status='active' WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    crate::admin::audit(
        &mut tx,
        None,
        "calibration_import",
        &id.to_string(),
        json!({"pool":file.pool,"engine_build":file.engine_build}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matches::Placement;

    fn player(seat: i32, place: i32, fixed: bool, r: f64, rd: f64) -> Participant {
        let before = Rating {
            r,
            rd,
            ..Rating::prior(false)
        };
        Participant {
            account_id: Some(Uuid::from_u128(seat as u128 + 1)),
            seat: Some(seat),
            place: Some(place),
            fixed,
            opponent: None,
            calibration_id: None,
            after: before.clone(),
            before,
        }
    }

    fn result() -> ResultPayload {
        ResultPayload {
            placements: vec![
                Placement { seat: 0, place: 1 },
                Placement { seat: 1, place: 2 },
            ],
            ended_at: DateTime::from_timestamp(1_000, 0).unwrap(),
            duration_secs: 60,
            moves: 5,
            extra: Value::Null,
        }
    }

    #[test]
    fn persisted_fixed_snapshot_and_monotonic_time_roundtrip() {
        let mut players = vec![
            player(0, 1, false, 1500.0, 100.0),
            player(1, 2, true, 1700.0, 30.0),
        ];
        players[0].before.last_rated_at = DateTime::from_timestamp(2_000, 0);
        players[0].after = players[0].before.clone();
        calculate("stratego:1v1", &mut players, &result()).unwrap();
        assert!(players[0].after.r > players[0].before.r);
        assert_eq!(
            players[0].after.last_rated_at,
            players[0].before.last_rated_at
        );
        assert_eq!(players[1].before, players[1].after);
        let loaded = snapshot(Some(serde_json::to_value(&players).unwrap()))
            .unwrap()
            .unwrap();
        let fixed = fixed_before(&loaded, players[1].account_id, Some(1), None).unwrap();
        assert_eq!(fixed.before.r, 1700.0);
    }

    #[test]
    fn pandemic_persistence_records_fixed_opponent_without_an_account() {
        let mut players = vec![
            player(0, 1, false, 1200.0, 80.0),
            player(1, 1, false, 1800.0, 80.0),
        ];
        let before = Rating {
            r: 1700.0,
            rd: 30.0,
            ..Rating::prior(false)
        };
        players.push(Participant {
            account_id: None,
            seat: None,
            place: None,
            fixed: true,
            opponent: Some(Opponent {
                difficulty: "standard".into(),
                players: 2,
            }),
            calibration_id: None,
            after: before.clone(),
            before,
        });
        let mut result = result();
        result.extra = json!({"won":true,"difficulty":"standard"});
        calculate("pandemic:coop", &mut players, &result).unwrap();
        assert!(((players[0].after.r - 1200.0) - (players[1].after.r - 1800.0)).abs() < 1e-8);
        assert_eq!(players[2].after, players[2].before);
        assert!(players[2].account_id.is_none());
    }

    #[tokio::test]
    #[ignore = "requires RATINGS_TEST_DATABASE_URL or DATABASE_URL; uses a unique isolated schema"]
    async fn postgres_replay_keeps_historical_anchors_sequence_and_voids_atomically() {
        use sqlx::Connection;
        let url = std::env::var("RATINGS_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("DATABASE_URL"))
            .expect("RATINGS_TEST_DATABASE_URL (or DATABASE_URL) must identify a test Postgres database");
        let schema = format!("ratings_test_{}", Uuid::new_v4().simple());
        let mut admin = PgConnection::connect(&url).await.unwrap();
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&mut admin)
            .await
            .unwrap();
        let search_schema = schema.clone();
        let db = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .after_connect(move |conn, _| {
                let schema = search_schema.clone();
                Box::pin(async move {
                    sqlx::query(&format!("SET search_path TO {schema},public"))
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect(&url)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0001_accounts.sql"))
            .execute(&db)
            .await
            .unwrap();
        let human = Uuid::new_v4();
        let bot = Uuid::new_v4();
        for (id, kind, name) in [(human, "full", "Human"), (bot, "bot", "Commander")] {
            sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,$2,$3)")
                .bind(id)
                .bind(kind)
                .bind(name)
                .execute(&db)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES('stratego','Stratego','https://stratego.test',$1)")
            .bind(vec![1_u8]).execute(&db).await.unwrap();
        sqlx::query("INSERT INTO ratings(account_id,pool,algo,r,rd,vol,fixed) VALUES($1,'stratego:1v1','glicko2',1700,30,0.06,true)")
            .bind(bot).execute(&db).await.unwrap();

        async fn record(db: &PgPool, human: Uuid, bot: Uuid, won: bool, ended: i64) -> Uuid {
            let id = Uuid::new_v4();
            let mut result = result();
            result.ended_at = DateTime::from_timestamp(ended, 123_000_000).unwrap();
            result.placements[0].place = if won { 1 } else { 2 };
            result.placements[1].place = if won { 2 } else { 1 };
            let mut tx = db.begin().await.unwrap();
            sqlx::query("INSERT INTO matches(id,game_id,local_ref,pool,rules_version,source,time_control,open_payload,open_eligibility,room_code) VALUES($1,'stratego',$1,'stratego:1v1','1','rated_bots','{}','{}','{}','TEST')")
                .bind(id).execute(&mut *tx).await.unwrap();
            for (seat, account, bot) in [(0, human, false), (1, bot, true)] {
                sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) VALUES($1,$2,$3,$4,$5)")
                    .bind(id).bind(seat).bind(account).bind(bot).bind(!bot).execute(&mut *tx).await.unwrap();
            }
            sqlx::query("INSERT INTO match_results(match_id,payload,payload_sha256,synthesized,rated,eligibility) VALUES($1,$2,$3,false,true,'{}')")
                .bind(id).bind(serde_json::to_value(&result).unwrap()).bind(vec![0_u8]).execute(&mut *tx).await.unwrap();
            apply(&mut tx, id, "stratego:1v1", &result, None)
                .await
                .unwrap();
            // The same committed event can never be applied twice.
            apply(&mut tx, id, "stratego:1v1", &result, None)
                .await
                .unwrap();
            sqlx::query("UPDATE matches SET status='finished' WHERE id=$1")
                .bind(id)
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            id
        }
        let first = record(&db, human, bot, true, 2000).await;
        let original: Value =
            sqlx::query_scalar("SELECT to_jsonb(r) FROM ratings r WHERE account_id=$1")
                .bind(human)
                .fetch_one(&db)
                .await
                .unwrap();
        let sequence: i64 = sqlx::query_scalar("SELECT seq FROM rating_events WHERE match_id=$1")
            .bind(first)
            .fetch_one(&db)
            .await
            .unwrap();
        // A new calibration changes the standing anchor, not history.
        sqlx::query("UPDATE ratings SET r=1000 WHERE account_id=$1")
            .bind(bot)
            .execute(&db)
            .await
            .unwrap();
        recompute(&db, Some("stratego:1v1".into()), None, None)
            .await
            .unwrap();
        let replayed: Value =
            sqlx::query_scalar("SELECT to_jsonb(r) FROM ratings r WHERE account_id=$1")
                .bind(human)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(original, replayed);
        assert_eq!(
            sequence,
            sqlx::query_scalar::<_, i64>("SELECT seq FROM rating_events WHERE match_id=$1")
                .bind(first)
                .fetch_one(&db)
                .await
                .unwrap()
        );
        let second = record(&db, human, bot, false, 1000).await;
        let timestamp: DateTime<Utc> =
            sqlx::query_scalar("SELECT last_rated_at FROM ratings WHERE account_id=$1")
                .bind(human)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(
            timestamp,
            DateTime::from_timestamp(2000, 123_000_000).unwrap()
        );
        recompute(&db, None, Some((first, "owner void".into())), None)
            .await
            .unwrap();
        let games: i32 = sqlx::query_scalar("SELECT games FROM ratings WHERE account_id=$1")
            .bind(human)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(games, 1);
        let fixed: f64 = sqlx::query_scalar("SELECT r FROM ratings WHERE account_id=$1")
            .bind(bot)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(fixed, 1000.0);
        let players: Value =
            sqlx::query_scalar("SELECT players FROM rating_events WHERE match_id=$1")
                .bind(second)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(players[0]["before"]["games"], 0);
        assert_eq!(players[1]["before"]["r"], 1000.0);
        db.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}
