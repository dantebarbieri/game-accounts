//! Shared account admission, health accounting and transactional match delivery.
//!
//! Staging calls never commit a caller's transaction. Commit the game action and
//! ledger together before publishing game state.
//!
//! # Integration surface
//!
//! - [`AccountsClient::from_env`] is **async** and loads
//!   `ACCOUNTS_INTERNAL_URL`, `ACCOUNTS_PUBLIC_URL` (also the JWT issuer),
//!   `ACCOUNTS_GAME_ID`, `ACCOUNTS_CREDENTIAL_FILE`, and `STATE_DIR`. It opens
//!   `STATE_DIR/game.db`. For Postgres, open [`Store::connect`] with a Postgres
//!   URL and use [`AccountsClient::with_transport`] and [`HttpTransport::new`].
//! - Call [`AccountsClient::start`] once and retain the returned
//!   [`client::BackgroundTasks`]. Health polling is independent of delivery.
//!   On graceful shutdown call [`Store::record_shutdown`] before dropping it.
//! - [`Store::begin`] returns [`StoreTx`]. Its async `open_match`,
//!   `seat_outcome`, `report_result`, and `abandon` return [`Staged`].
//!   `put_room`, `append_action`, `write_replay`, and `put_clock` use that same
//!   transaction. `commit` is the durability/publication boundary; `rollback`
//!   or dropping the transaction publishes nothing. `connection` exposes the
//!   underlying `sqlx::AnyConnection` for additional game-owned tables.
//! - [`AccountsClient::verify`] is synchronous and offline. [`HelloAuth`]
//!   enforces the five-second first-frame deadline. Every join, including a
//!   matched join, must call verification. Subscribe with `events()` and close
//!   sockets selected by [`TokenVerifier::closes_player`] using code 4401.
//!   Handle broadcast receiver lag with `admitted_player_allowed`, which does
//!   not expire already established sockets. Clients without a cached snapshot
//!   refuse admissions until their first snapshot. Cached state is usable
//!   offline; all access tokens expire after at most ten minutes.
//! - [`AccountsClient::open_queued_match`] owns and commits its transaction,
//!   waits for a 2xx before allowing gameplay, and durably stages no-contest
//!   abandonment after an uncertain timeout. On restart enumerate
//!   [`Store::ledger_entries`] and call [`Store::recover`] for each entry: true
//!   for a replayable game, false for corruption.
//!   Pending terminals are never replaced. Recover an unstarted queue room
//!   before starting delivery; its open is never resent after the lease.
//! - `status()` and `penalties_allowed()` check poll freshness on every call.
//!   Check the latter in the same step as staging a penalty. To persist clock
//!   changes, combine `clock_intervals(now)` with any deploy-quiesce intervals,
//!   then call [`StoreTx::credit_clock`] and append the game's `clock_adjusted`
//!   action before committing. `clock_intervals` includes persisted server
//!   downtime and accounts intervals; [`clock_credit`] merges overlaps.
//! - Wire DTOs live in [`protocol`]. IDs are UUIDs; Rust timestamps are Unix
//!   seconds, serialized as RFC3339 on match/event HTTP APIs (JWTs stay numeric).
//!   `OpenMatch` includes `local_ref`; `/result` wraps `MatchResult` in `payload`.
//!   Any bot seat makes the match casual, including Pandemic teammates.
//!   All-human Pandemic uses `source=room`, `rated=true`, and
//!   `MatchResult.extra={won,difficulty}`.
//!   `TimeControl` uses external snake-case tags; `AccountsEvent` uses a PascalCase
//!   `type` discriminator, flattened beside `EventEnvelope.seq`. SSE may put the
//!   discriminator in `event:` and sequence in `id:` instead. Generic
//!   `Revoked{kind,subject,until}` is normalized to session/account/key events.
//!   Id-less supplemental SSE events use `seq=0` without advancing the cursor.
//!   Sequences increase but need not be contiguous.
//! - [`StoreTx::report_history`] stages a [`HistoryReport`] (game history for
//!   saved accounts, including abandoned/forfeited games and anonymous seats)
//!   in the caller's transaction; delivery retries like the ledger. Contract:
//!   `docs/history.md`.
//! - [`Store::share_replay`], [`Store::stop_sharing_replay`] and
//!   [`AccountsClient::shared_replay`] keep public links to finished replays;
//!   [`shared_names`] hides the other people in them. Contract:
//!   `docs/replay-links.md`.
//! - [`AccountsClient::turn`], `room_request_ack`, and `presence` are async
//!   best-effort calls with explicit errors. Current turn snapshots are cached
//!   and resent at startup and on stream reconnect. `refresh_bots` persists the bot map;
//!   `bots` reads its durable cache.
//!
//! # Operational constraints
//!
//! Run one process/worker per game store. HTTP delivery is at least once, FIFO
//! per match, with one-second exponential backoff capped at five minutes.
//! A 422 parks that match (`Store::unpark` releases it); a 409 is logged and
//! acknowledged. A ledger is retained until its terminal acknowledgment.
//! Tables use portable text JSON bodies rather than requiring game-specific SQL
//! layouts. Game replay/compatibility checks, action filtering, quiescing,
//! emitting initial current-turn snapshots, and broadcasting only after
//! commit remain the integrating game's responsibilities.
//!
//! # Validation
//!
//! `cargo test -p game-accounts --all-features` runs the focused suite, including
//! a real force-killed SQLite writer. To include the PostgreSQL transaction gate,
//! set `GAME_ACCOUNTS_TEST_POSTGRES` to an isolated database URL and append
//! `-- --include-ignored`. The process-kill test interrupts a running commit
//! loop; it does not pretend to select an exact instruction inside SQLite fsync.

pub mod auth;
pub mod client;
pub mod health;
pub mod protocol;
pub mod share;
pub mod store;

#[cfg(feature = "dev-fake")]
pub mod fake;

pub use auth::{AuthError, HelloAuth, Player, TokenVerifier};
pub use client::{
    AccountsClient, ClientConfig, ClientError, DeliveryReport, HttpTransport, QueuedOpenError,
    Transport, WireResponse,
};
pub use health::{clock_credit, ClockCredit, Health, HealthMachine, Unavailability};
pub use protocol::*;
pub use share::{
    shared_names, ReplayShare, ShareList, ShareState, SharedSeat, SHARED_HEADERS, SHARE_TOKEN_LEN,
};
pub use store::{
    DeliveryItem, GameClock, GameRoom, LedgerEntry, LoggedAction, RecordError, ReplayBundle,
    Staged, Store, StoreTx,
};
