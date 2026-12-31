use crate::{
    health::{clock_credit, Unavailability},
    protocol::*,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{
    any::{AnyPoolOptions, AnyRow},
    Any, AnyConnection, AnyPool, Row, Transaction,
};
use std::{collections::HashSet, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::sync::Mutex;

#[derive(Debug, Error)]
pub enum RecordError {
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("match not staged")]
    MissingMatch,
    #[error("conflicting ledger item")]
    Conflict,
    #[error("invalid match data: {0}")]
    Invalid(&'static str),
}

/// Not durable until the enclosing StoreTx commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "commit the caller's transaction before publishing the game action"]
pub struct Staged;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Acknowledged<T> {
    pub item: T,
    pub acked: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub open: Acknowledged<OpenMatch>,
    pub outcomes: Vec<Acknowledged<SeatOutcome>>,
    pub terminal: Option<Acknowledged<Terminal>>,
    #[serde(default)]
    pub queued_waiting: bool,
    #[serde(default)]
    pub opened: Option<Opened>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DeliveryItem {
    Open(OpenMatch),
    Outcome(SeatOutcome),
    Terminal(Terminal),
}

impl LedgerEntry {
    pub fn next_item(&self) -> Option<DeliveryItem> {
        if self.queued_waiting {
            return None;
        }
        if !self.open.acked {
            return Some(DeliveryItem::Open(self.open.item.clone()));
        }
        if let Some(outcome) = self.outcomes.iter().find(|o| !o.acked) {
            return Some(DeliveryItem::Outcome(outcome.item.clone()));
        }
        self.terminal
            .as_ref()
            .filter(|t| !t.acked)
            .map(|t| DeliveryItem::Terminal(t.item.clone()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameRoom {
    pub local_ref: MatchRef,
    pub room_code: String,
    pub seats: Vec<Seat>,
    pub config: Value,
    pub rules_rev: u32,
    pub engine_build: String,
    pub status: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoggedAction {
    pub idx: u64,
    pub actor_seat: Option<u16>,
    pub action: Value,
    pub state_hash: String,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayBundle {
    pub replay_format: u32,
    pub rules_rev: u32,
    pub engine_build: String,
    /// Opaque engine-independent bundle, conventionally zstd JSON, base64 encoded.
    pub bundle: String,
    pub finished_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameClock {
    pub local_ref: MatchRef,
    pub seat: u16,
    pub turn_rev: u64,
    pub turn_started_at: i64,
    pub period_secs: i64,
    pub credited_secs: i64,
    pub deadline: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ServerLiveness {
    alive_at: i64,
    shutdown_at: Option<i64>,
}

#[derive(Clone)]
pub struct Store {
    pool: AnyPool,
    postgres: bool,
    pub(crate) delivery_lock: Arc<Mutex<()>>,
}

pub struct StoreTx<'a> {
    tx: Transaction<'a, Any>,
    postgres: bool,
}

impl Store {
    /// SQLite URLs must use mode=rwc (or an existing database). Every connection
    /// uses WAL, synchronous=FULL, and a five-second busy timeout.
    pub async fn connect(url: &str) -> Result<Self, RecordError> {
        sqlx::any::install_default_drivers();
        let postgres = url.starts_with("postgres:") || url.starts_with("postgresql:");
        let pool = AnyPoolOptions::new()
            .max_connections(if url.contains(":memory:") { 1 } else { 5 })
            .after_connect(move |conn, _| {
                Box::pin(async move {
                    if !postgres {
                        for pragma in [
                            "PRAGMA busy_timeout=5000",
                            "PRAGMA journal_mode=WAL",
                            "PRAGMA synchronous=FULL",
                            "PRAGMA foreign_keys=ON",
                        ] {
                            sqlx::query(pragma).execute(&mut *conn).await?;
                        }
                    }
                    Ok(())
                })
            })
            .acquire_timeout(Duration::from_secs(10))
            .connect(url)
            .await?;
        let store = Self {
            pool,
            postgres,
            delivery_lock: Arc::new(Mutex::new(())),
        };
        for ddl in [
            "CREATE TABLE IF NOT EXISTS accounts_ledger (local_ref TEXT PRIMARY KEY, body TEXT NOT NULL, attempts BIGINT NOT NULL DEFAULT 0, next_attempt BIGINT NOT NULL DEFAULT 0, parked BIGINT NOT NULL DEFAULT 0, deliverable BIGINT NOT NULL DEFAULT 1)",
            "CREATE TABLE IF NOT EXISTS accounts_cache (cache_key TEXT PRIMARY KEY, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS game_rooms (local_ref TEXT PRIMARY KEY, body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS game_actions (local_ref TEXT NOT NULL REFERENCES game_rooms(local_ref), idx BIGINT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(local_ref, idx))",
            "CREATE TABLE IF NOT EXISTS game_replays (local_ref TEXT PRIMARY KEY REFERENCES game_rooms(local_ref), body TEXT NOT NULL)",
            "CREATE TABLE IF NOT EXISTS game_clocks (local_ref TEXT NOT NULL, seat BIGINT NOT NULL, body TEXT NOT NULL, PRIMARY KEY(local_ref,seat))",
            "CREATE TABLE IF NOT EXISTS accounts_history_outbox (local_ref TEXT PRIMARY KEY, body TEXT NOT NULL, attempts BIGINT NOT NULL DEFAULT 0, next_attempt BIGINT NOT NULL DEFAULT 0, parked BIGINT NOT NULL DEFAULT 0)",
            "CREATE TABLE IF NOT EXISTS replay_shares (token TEXT PRIMARY KEY, local_ref TEXT NOT NULL, account_id TEXT NOT NULL, created_at BIGINT NOT NULL, UNIQUE(local_ref, account_id))",
            "CREATE INDEX IF NOT EXISTS replay_shares_account ON replay_shares (account_id)",
        ] {
            sqlx::query(ddl).execute(&store.pool).await?;
        }
        Ok(store)
    }

    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    pub async fn begin(&self) -> Result<StoreTx<'_>, RecordError> {
        // SQLite's first statement obtains the write reservation. This prevents
        // read-then-upgrade races when a caller stages multiple ledger items.
        let mut tx = self.pool.begin().await?;
        if !self.postgres {
            sqlx::query("UPDATE accounts_cache SET body=body WHERE cache_key='__writer_lock'")
                .execute(&mut *tx)
                .await?;
        }
        Ok(StoreTx {
            tx,
            postgres: self.postgres,
        })
    }

    pub async fn ledger(&self, local_ref: MatchRef) -> Result<Option<LedgerEntry>, RecordError> {
        let row = sqlx::query(&self.sql("SELECT body FROM accounts_ledger WHERE local_ref=?"))
            .bind(local_ref.to_string())
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    /// Includes fully acknowledged, still-active matches and unstarted queue
    /// rooms. Run recovery over this list before starting background delivery.
    pub async fn ledger_entries(&self) -> Result<Vec<(MatchRef, LedgerEntry)>, RecordError> {
        let rows = sqlx::query("SELECT local_ref,body FROM accounts_ledger ORDER BY local_ref")
            .fetch_all(&self.pool)
            .await?;
        rows.into_iter()
            .map(|row| {
                let id: String = row.try_get("local_ref")?;
                Ok((
                    id.parse()
                        .map_err(|_| RecordError::Invalid("stored local_ref"))?,
                    decode_row(&row)?,
                ))
            })
            .collect()
    }

    pub async fn pending(
        &self,
        now: i64,
        limit: u32,
    ) -> Result<Vec<(MatchRef, LedgerEntry, i64)>, RecordError> {
        let rows = sqlx::query(&self.sql("SELECT local_ref, body, attempts FROM accounts_ledger WHERE deliverable=1 AND parked=0 AND next_attempt<=? ORDER BY next_attempt, local_ref LIMIT ?"))
            .bind(now).bind(i64::from(limit)).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|r| {
                let id: String = r.try_get("local_ref")?;
                Ok((
                    id.parse()
                        .map_err(|_| RecordError::Invalid("stored local_ref"))?,
                    decode_row(&r)?,
                    r.try_get("attempts")?,
                ))
            })
            .collect()
    }

    pub async fn cache_get<T: serde::de::DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<T>, RecordError> {
        let row = sqlx::query(&self.sql("SELECT body FROM accounts_cache WHERE cache_key=?"))
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    pub async fn cache_put<T: Serialize>(&self, key: &str, value: &T) -> Result<(), RecordError> {
        sqlx::query(&self.sql("INSERT INTO accounts_cache(cache_key,body) VALUES(?,?) ON CONFLICT(cache_key) DO UPDATE SET body=excluded.body"))
            .bind(key).bind(serde_json::to_string(value)?).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn cached_turns(&self) -> Result<Vec<(MatchRef, TurnState)>, RecordError> {
        let rows =
            sqlx::query("SELECT cache_key,body FROM accounts_cache WHERE cache_key LIKE 'turn:%'")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|row| {
                let key: String = row.try_get("cache_key")?;
                let id = key
                    .strip_prefix("turn:")
                    .ok_or(RecordError::Invalid("turn cache key"))?
                    .parse()
                    .map_err(|_| RecordError::Invalid("turn cache local_ref"))?;
                Ok((id, decode_row(&row)?))
            })
            .collect()
    }

    pub async fn active_rooms(&self) -> Result<Vec<GameRoom>, RecordError> {
        let rows = sqlx::query("SELECT body FROM game_rooms")
            .fetch_all(&self.pool)
            .await?;
        let rooms: Vec<GameRoom> = rows.iter().map(decode_row).collect::<Result<_, _>>()?;
        Ok(rooms.into_iter().filter(|r| r.status == "active").collect())
    }

    pub async fn actions(&self, local_ref: MatchRef) -> Result<Vec<LoggedAction>, RecordError> {
        let rows =
            sqlx::query(&self.sql("SELECT body FROM game_actions WHERE local_ref=? ORDER BY idx"))
                .bind(local_ref.to_string())
                .fetch_all(&self.pool)
                .await?;
        rows.iter().map(decode_row).collect()
    }

    pub async fn replay(&self, local_ref: MatchRef) -> Result<Option<ReplayBundle>, RecordError> {
        let row = sqlx::query(&self.sql("SELECT body FROM game_replays WHERE local_ref=?"))
            .bind(local_ref.to_string())
            .fetch_optional(&self.pool)
            .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    pub async fn clock(&self, id: MatchRef, seat: u16) -> Result<Option<GameClock>, RecordError> {
        let row =
            sqlx::query(&self.sql("SELECT body FROM game_clocks WHERE local_ref=? AND seat=?"))
                .bind(id.to_string())
                .bind(i64::from(seat))
                .fetch_optional(&self.pool)
                .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    /// Call once at process start, before serving games; downtime starts at the
    /// last graceful shutdown, or the last durable heartbeat after a crash.
    pub async fn record_startup(&self, now: i64) -> Result<(), RecordError> {
        let mut tx = self.begin().await?;
        let liveness = tx.cache_get::<ServerLiveness>("server_liveness").await?;
        let mut intervals = tx
            .cache_get::<Vec<Unavailability>>("server_unavailability")
            .await?
            .unwrap_or_default();
        if let Some(liveness) = liveness {
            let from_at = liveness.shutdown_at.unwrap_or(liveness.alive_at);
            if from_at < now {
                intervals.push(Unavailability {
                    from_at,
                    to_at: Some(now),
                });
            }
        }
        tx.cache_put("server_unavailability", &intervals).await?;
        tx.cache_put(
            "server_liveness",
            &ServerLiveness {
                alive_at: now,
                shutdown_at: None,
            },
        )
        .await?;
        tx.commit().await
    }

    pub async fn record_alive(&self, now: i64) -> Result<(), RecordError> {
        self.cache_put(
            "server_liveness",
            &ServerLiveness {
                alive_at: now,
                shutdown_at: None,
            },
        )
        .await
    }

    pub async fn record_shutdown(&self, now: i64) -> Result<(), RecordError> {
        self.cache_put(
            "server_liveness",
            &ServerLiveness {
                alive_at: now,
                shutdown_at: Some(now),
            },
        )
        .await
    }

    pub async fn server_unavailability(&self) -> Result<Vec<Unavailability>, RecordError> {
        Ok(self
            .cache_get("server_unavailability")
            .await?
            .unwrap_or_default())
    }

    /// Staged history reports awaiting delivery, oldest first.
    pub async fn pending_history(
        &self,
        now: i64,
        limit: u32,
    ) -> Result<Vec<(MatchRef, HistoryReport, i64)>, RecordError> {
        let rows = sqlx::query(&self.sql("SELECT local_ref, body, attempts FROM accounts_history_outbox WHERE parked=0 AND next_attempt<=? ORDER BY next_attempt, local_ref LIMIT ?"))
            .bind(now).bind(i64::from(limit)).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(|r| {
                let id: String = r.try_get("local_ref")?;
                Ok((
                    id.parse()
                        .map_err(|_| RecordError::Invalid("stored local_ref"))?,
                    decode_row(&r)?,
                    r.try_get("attempts")?,
                ))
            })
            .collect()
    }

    /// A report that is still waiting (or parked) for delivery.
    pub async fn history_report(
        &self,
        local_ref: MatchRef,
    ) -> Result<Option<HistoryReport>, RecordError> {
        let row =
            sqlx::query(&self.sql("SELECT body FROM accounts_history_outbox WHERE local_ref=?"))
                .bind(local_ref.to_string())
                .fetch_optional(&self.pool)
                .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    pub async fn unpark_history(&self, local_ref: MatchRef) -> Result<(), RecordError> {
        sqlx::query(&self.sql(
            "UPDATE accounts_history_outbox SET parked=0, next_attempt=0, attempts=0 WHERE local_ref=?",
        ))
        .bind(local_ref.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_history_parked(&self, local_ref: MatchRef) -> Result<bool, RecordError> {
        Ok(
            sqlx::query(&self.sql("SELECT parked FROM accounts_history_outbox WHERE local_ref=?"))
                .bind(local_ref.to_string())
                .fetch_optional(&self.pool)
                .await?
                .map(|r| r.try_get::<i64, _>("parked"))
                .transpose()?
                .unwrap_or(0)
                != 0,
        )
    }

    pub(crate) async fn history_delivered(
        &self,
        id: MatchRef,
        sent: &HistoryReport,
    ) -> Result<(), RecordError> {
        // Only remove the exact report that was sent.
        sqlx::query(&self.sql("DELETE FROM accounts_history_outbox WHERE local_ref=? AND body=?"))
            .bind(id.to_string())
            .bind(serde_json::to_string(sent)?)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub(crate) async fn history_failed(
        &self,
        id: MatchRef,
        now: i64,
        attempts: i64,
        parked: bool,
    ) -> Result<(), RecordError> {
        let delay = 1_i64
            .checked_shl(attempts.clamp(0, 9) as u32)
            .unwrap_or(300)
            .min(300);
        sqlx::query(&self.sql("UPDATE accounts_history_outbox SET attempts=attempts+1,next_attempt=?,parked=? WHERE local_ref=?"))
            .bind(now.saturating_add(delay)).bind(i64::from(parked)).bind(id.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn unpark(&self, local_ref: MatchRef) -> Result<(), RecordError> {
        sqlx::query(&self.sql(
            "UPDATE accounts_ledger SET parked=0, next_attempt=0, attempts=0 WHERE local_ref=?",
        ))
        .bind(local_ref.to_string())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn is_parked(&self, local_ref: MatchRef) -> Result<bool, RecordError> {
        Ok(
            sqlx::query(&self.sql("SELECT parked FROM accounts_ledger WHERE local_ref=?"))
                .bind(local_ref.to_string())
                .fetch_optional(&self.pool)
                .await?
                .map(|r| r.try_get::<i64, _>("parked"))
                .transpose()?
                .unwrap_or(0)
                != 0,
        )
    }

    /// Recovery never overwrites a committed terminal. The game decides whether
    /// replay succeeded; an ordinary restart must pass resumable=true.
    pub async fn recover(&self, local_ref: MatchRef, resumable: bool) -> Result<(), RecordError> {
        let mut tx = self.begin().await?;
        let mut entry = tx.load(local_ref).await?.ok_or(RecordError::MissingMatch)?;
        if entry.terminal.is_none() && (entry.queued_waiting || !resumable) {
            let reason = if entry.queued_waiting {
                AbandonReason::NoContest
            } else {
                AbandonReason::Unrecoverable
            };
            if entry.queued_waiting {
                entry.open.acked = true;
                entry.queued_waiting = false;
            }
            entry.terminal = Some(Acknowledged {
                item: Terminal::Abandon { reason },
                acked: false,
            });
            tx.save(local_ref, &entry).await?;
        }
        tx.commit().await
    }

    pub(crate) async fn acknowledge(
        &self,
        id: MatchRef,
        sent: &DeliveryItem,
        opened: Option<Opened>,
    ) -> Result<(), RecordError> {
        let mut tx = self.begin().await?;
        let Some(mut entry) = tx.load(id).await? else {
            return tx.commit().await;
        };
        if entry.next_item().as_ref() != Some(sent) {
            return Err(RecordError::Conflict);
        }
        match sent {
            DeliveryItem::Open(_) => {
                entry.open.acked = true;
                entry.opened = opened;
            }
            DeliveryItem::Outcome(outcome) => {
                entry
                    .outcomes
                    .iter_mut()
                    .find(|o| &o.item == outcome)
                    .ok_or(RecordError::Conflict)?
                    .acked = true;
            }
            DeliveryItem::Terminal(_) => {
                tx.delete(id).await?;
                sqlx::query(&tx.sql("DELETE FROM accounts_cache WHERE cache_key=?"))
                    .bind(format!("turn:{id}"))
                    .execute(tx.connection())
                    .await?;
                return tx.commit().await;
            }
        }
        tx.save(id, &entry).await?;
        sqlx::query(
            &tx.sql("UPDATE accounts_ledger SET attempts=0,next_attempt=0 WHERE local_ref=?"),
        )
        .bind(id.to_string())
        .execute(tx.connection())
        .await?;
        tx.commit().await
    }

    pub(crate) async fn failed(
        &self,
        id: MatchRef,
        now: i64,
        attempts: i64,
        parked: bool,
    ) -> Result<(), RecordError> {
        let delay = 1_i64
            .checked_shl(attempts.clamp(0, 9) as u32)
            .unwrap_or(300)
            .min(300);
        sqlx::query(&self.sql("UPDATE accounts_ledger SET attempts=attempts+1,next_attempt=?,parked=? WHERE local_ref=?"))
            .bind(now.saturating_add(delay)).bind(i64::from(parked)).bind(id.to_string()).execute(&self.pool).await?;
        Ok(())
    }

    pub(crate) fn sql(&self, sql: &str) -> String {
        dialect(sql, self.postgres)
    }
}

impl StoreTx<'_> {
    pub fn connection(&mut self) -> &mut AnyConnection {
        &mut self.tx
    }
    pub async fn commit(self) -> Result<(), RecordError> {
        Ok(self.tx.commit().await?)
    }
    pub async fn rollback(self) -> Result<(), RecordError> {
        Ok(self.tx.rollback().await?)
    }
    pub fn sql(&self, sql: &str) -> String {
        dialect(sql, self.postgres)
    }

    pub async fn cache_get<T: serde::de::DeserializeOwned>(
        &mut self,
        key: &str,
    ) -> Result<Option<T>, RecordError> {
        let row = sqlx::query(&self.sql("SELECT body FROM accounts_cache WHERE cache_key=?"))
            .bind(key)
            .fetch_optional(self.connection())
            .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    pub async fn cache_put<T: Serialize>(
        &mut self,
        key: &str,
        value: &T,
    ) -> Result<(), RecordError> {
        sqlx::query(&self.sql("INSERT INTO accounts_cache(cache_key,body) VALUES(?,?) ON CONFLICT(cache_key) DO UPDATE SET body=excluded.body"))
            .bind(key).bind(serde_json::to_string(value)?).execute(self.connection()).await?;
        Ok(())
    }

    pub async fn put_clock(&mut self, clock: &GameClock) -> Result<(), RecordError> {
        sqlx::query(&self.sql("INSERT INTO game_clocks(local_ref,seat,body) VALUES(?,?,?) ON CONFLICT(local_ref,seat) DO UPDATE SET body=excluded.body"))
            .bind(clock.local_ref.to_string()).bind(i64::from(clock.seat)).bind(serde_json::to_string(clock)?).execute(self.connection()).await?;
        Ok(())
    }

    /// Recompute and stage a clock in the same commit as the action that
    /// starts/adjusts the turn. Caller also appends its clock_adjusted log entry.
    pub async fn credit_clock(
        &mut self,
        clock: &mut GameClock,
        now: i64,
        intervals: &[Unavailability],
    ) -> Result<(), RecordError> {
        let credit = clock_credit(clock.turn_started_at, clock.period_secs, now, intervals);
        clock.credited_secs = credit.credited_secs;
        clock.deadline = credit.deadline;
        self.put_clock(clock).await
    }

    pub async fn open_match(&mut self, open: OpenMatch) -> Result<Staged, RecordError> {
        if open.seats.is_empty() || open.pool.is_empty() || open.rules_version.is_empty() {
            return Err(RecordError::Invalid("empty open fields"));
        }
        let seats: HashSet<_> = open.seats.iter().map(|s| s.seat).collect();
        let humans: Vec<_> = open
            .seats
            .iter()
            .filter(|s| !s.bot)
            .map(|s| s.account_id)
            .collect();
        let accounts: HashSet<_> = humans.iter().collect();
        if seats.len() != open.seats.len() || accounts.len() != humans.len() {
            return Err(RecordError::Invalid("duplicate seat or account"));
        }
        if matches!(open.time_control, TimeControl::Correspondence { days } if ![1, 3, 7].contains(&days))
        {
            return Err(RecordError::Invalid("correspondence days"));
        }
        if let Some(existing) = self.load(open.local_ref).await? {
            return if existing.open.item == open {
                Ok(Staged)
            } else {
                Err(RecordError::Conflict)
            };
        }
        let entry = LedgerEntry {
            open: Acknowledged {
                item: open.clone(),
                acked: false,
            },
            outcomes: vec![],
            terminal: None,
            queued_waiting: false,
            opened: None,
        };
        sqlx::query(&self.sql("INSERT INTO accounts_ledger(local_ref,body) VALUES(?,?)"))
            .bind(open.local_ref.to_string())
            .bind(serde_json::to_string(&entry)?)
            .execute(self.connection())
            .await?;
        Ok(Staged)
    }

    pub async fn seat_outcome(
        &mut self,
        id: MatchRef,
        outcome: SeatOutcome,
    ) -> Result<Staged, RecordError> {
        let mut entry = self.load(id).await?.ok_or(RecordError::MissingMatch)?;
        if let Some(existing) = entry.outcomes.iter().find(|o| o.item.seat == outcome.seat) {
            return if existing.item == outcome {
                Ok(Staged)
            } else {
                Err(RecordError::Conflict)
            };
        }
        if entry.terminal.is_some() {
            return Err(RecordError::Conflict);
        }
        if !entry.open.item.seats.iter().any(|s| s.seat == outcome.seat)
            || (outcome.kind == OutcomeKind::Finished) != outcome.place.is_some()
            || outcome
                .place
                .is_some_and(|p| p == 0 || p as usize > entry.open.item.seats.len())
        {
            return Err(RecordError::Invalid("seat outcome"));
        }
        entry.outcomes.push(Acknowledged {
            item: outcome,
            acked: false,
        });
        self.save(id, &entry).await?;
        Ok(Staged)
    }

    pub async fn report_result(
        &mut self,
        id: MatchRef,
        result: MatchResult,
    ) -> Result<Staged, RecordError> {
        self.terminal(id, Terminal::Result(result)).await
    }

    pub async fn abandon(
        &mut self,
        id: MatchRef,
        reason: AbandonReason,
    ) -> Result<Staged, RecordError> {
        self.terminal(id, Terminal::Abandon { reason }).await
    }

    async fn terminal(&mut self, id: MatchRef, terminal: Terminal) -> Result<Staged, RecordError> {
        let mut entry = self.load(id).await?.ok_or(RecordError::MissingMatch)?;
        if let Some(existing) = &entry.terminal {
            return if existing.item == terminal {
                Ok(Staged)
            } else {
                Err(RecordError::Conflict)
            };
        }
        entry.terminal = Some(Acknowledged {
            item: terminal,
            acked: false,
        });
        self.save(id, &entry).await?;
        Ok(Staged)
    }

    /// Stage the game's history report in the caller's transaction, normally
    /// the one that writes the final action and replay. Independent of the
    /// match ledger: it needs no `open_match` and is delivered separately.
    /// Restaging an identical report is a no-op; a different one conflicts.
    pub async fn report_history(
        &mut self,
        id: MatchRef,
        report: &HistoryReport,
    ) -> Result<Staged, RecordError> {
        let seats: HashSet<_> = report.seats.iter().map(|s| s.seat).collect();
        if report.schema != HISTORY_SCHEMA
            || report.seats.is_empty()
            || report.seats.len() > 8
            || seats.len() != report.seats.len()
            || report.rules_version.is_empty()
        {
            return Err(RecordError::Invalid("history report"));
        }
        let abandoned = report.end == HistoryEnd::Abandoned;
        if report.seats.iter().any(|s| {
            (s.kind == HistorySeatKind::Bot) != s.bot.is_some()
                || (abandoned && (s.result != SeatResult::None || s.end == SeatEnd::Completed))
                || (!abandoned && s.end == SeatEnd::Abandoned)
        }) {
            return Err(RecordError::Invalid("history seat"));
        }
        let body = serde_json::to_string(report)?;
        let existing =
            sqlx::query(&self.sql("SELECT body FROM accounts_history_outbox WHERE local_ref=?"))
                .bind(id.to_string())
                .fetch_optional(self.connection())
                .await?;
        if let Some(row) = existing {
            let stored: String = row.try_get("body")?;
            return if stored == body {
                Ok(Staged)
            } else {
                Err(RecordError::Conflict)
            };
        }
        sqlx::query(&self.sql("INSERT INTO accounts_history_outbox(local_ref,body) VALUES(?,?)"))
            .bind(id.to_string())
            .bind(body)
            .execute(self.connection())
            .await?;
        Ok(Staged)
    }

    pub async fn put_room(&mut self, room: &GameRoom) -> Result<(), RecordError> {
        sqlx::query(&self.sql("INSERT INTO game_rooms(local_ref,body) VALUES(?,?) ON CONFLICT(local_ref) DO UPDATE SET body=excluded.body"))
            .bind(room.local_ref.to_string()).bind(serde_json::to_string(room)?).execute(self.connection()).await?;
        Ok(())
    }

    pub async fn append_action(
        &mut self,
        id: MatchRef,
        action: &LoggedAction,
    ) -> Result<(), RecordError> {
        let previous: i64 = sqlx::query(
            &self.sql("SELECT COALESCE(MAX(idx),0) AS idx FROM game_actions WHERE local_ref=?"),
        )
        .bind(id.to_string())
        .fetch_one(self.connection())
        .await?
        .try_get("idx")?;
        if action.idx != (previous as u64).saturating_add(1) || action.idx > i64::MAX as u64 {
            return Err(RecordError::Invalid("nonsequential action index"));
        }
        sqlx::query(&self.sql("INSERT INTO game_actions(local_ref,idx,body) VALUES(?,?,?)"))
            .bind(id.to_string())
            .bind(action.idx as i64)
            .bind(serde_json::to_string(action)?)
            .execute(self.connection())
            .await?;
        Ok(())
    }

    pub async fn write_replay(
        &mut self,
        id: MatchRef,
        replay: &ReplayBundle,
    ) -> Result<(), RecordError> {
        sqlx::query(&self.sql("INSERT INTO game_replays(local_ref,body) VALUES(?,?) ON CONFLICT(local_ref) DO NOTHING"))
            .bind(id.to_string()).bind(serde_json::to_string(replay)?).execute(self.connection()).await?;
        Ok(())
    }

    pub(crate) async fn load(&mut self, id: MatchRef) -> Result<Option<LedgerEntry>, RecordError> {
        let mut sql = self.sql("SELECT body FROM accounts_ledger WHERE local_ref=?");
        if self.postgres {
            sql.push_str(" FOR UPDATE");
        }
        let row = sqlx::query(&sql)
            .bind(id.to_string())
            .fetch_optional(self.connection())
            .await?;
        row.map(|r| decode_row(&r)).transpose()
    }

    pub(crate) async fn save(
        &mut self,
        id: MatchRef,
        entry: &LedgerEntry,
    ) -> Result<(), RecordError> {
        sqlx::query(&self.sql("UPDATE accounts_ledger SET body=?,deliverable=? WHERE local_ref=?"))
            .bind(serde_json::to_string(entry)?)
            .bind(i64::from(entry.next_item().is_some()))
            .bind(id.to_string())
            .execute(self.connection())
            .await?;
        Ok(())
    }

    pub(crate) async fn delete(&mut self, id: MatchRef) -> Result<(), RecordError> {
        sqlx::query(&self.sql("DELETE FROM accounts_ledger WHERE local_ref=?"))
            .bind(id.to_string())
            .execute(self.connection())
            .await?;
        Ok(())
    }
}

fn decode_row<T: serde::de::DeserializeOwned>(row: &AnyRow) -> Result<T, RecordError> {
    let body: String = row.try_get("body")?;
    Ok(serde_json::from_str(&body)?)
}

fn dialect(sql: &str, postgres: bool) -> String {
    if !postgres {
        return sql.to_owned();
    }
    let mut index = 0;
    sql.chars().fold(String::new(), |mut output, ch| {
        if ch == '?' {
            index += 1;
            output.push_str(&format!("${index}"));
        } else {
            output.push(ch);
        }
        output
    })
}
