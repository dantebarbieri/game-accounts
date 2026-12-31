use game_accounts::{
    client::unix_now,
    fake::{FakeAccounts, FakeIssuer},
    store::{GameRoom, LoggedAction},
    *,
};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const ISSUER: &str = "https://accounts.danteb.com";

fn open() -> OpenMatch {
    OpenMatch {
        local_ref: Uuid::new_v4(),
        pool: "stratego:1v1".into(),
        rules_version: "1".into(),
        source: MatchSource::Room,
        request_id: None,
        room_code: "ABCD".into(),
        seats: (0..2)
            .map(|seat| Seat {
                seat,
                account_id: Uuid::new_v4(),
                bot: false,
            })
            .collect(),
        time_control: TimeControl::Realtime { turn_secs: 60 },
        rated: false,
        variant: "stratego".into(),
        config: Value::Null,
    }
}

fn result() -> MatchResult {
    MatchResult {
        placements: vec![
            Placement { seat: 0, place: 2 },
            Placement { seat: 1, place: 1 },
        ],
        ended_at: 20,
        duration_secs: 10,
        moves: 1,
        extra: json!({"retained": ["exact", "payload"]}),
    }
}

fn forfeit() -> SeatOutcome {
    SeatOutcome {
        seat: 0,
        kind: OutcomeKind::Resign,
        place: None,
        at: 10,
    }
}

fn room(open: &OpenMatch) -> GameRoom {
    GameRoom {
        local_ref: open.local_ref,
        room_code: open.room_code.clone(),
        seats: open.seats.clone(),
        config: json!({"seed": 7}),
        rules_rev: 1,
        engine_build: "test".into(),
        status: "active".into(),
        updated_at: 10,
    }
}

fn action(idx: u64) -> LoggedAction {
    LoggedAction {
        idx,
        actor_seat: Some(0),
        action: json!({"resign": true}),
        state_hash: "full-state-hash".into(),
        at: 10,
    }
}

async fn client(store: Store, fake: Arc<FakeAccounts>) -> AccountsClient {
    AccountsClient::with_transport(ISSUER, "stratego", store, fake, 0)
        .await
        .unwrap()
}

async fn memory() -> (Store, AccountsClient, Arc<FakeAccounts>) {
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let client = client(store.clone(), fake.clone()).await;
    (store, client, fake)
}

#[tokio::test]
async fn accepting_new_control_uses_scoped_endpoint_and_surfaces_failures() {
    let (_, client, fake) = memory().await;
    client.set_accepting_new(false).await.unwrap();
    client.set_accepting_new(true).await.unwrap();
    let calls = fake.calls();
    let controls = calls
        .iter()
        .filter(|(_, path, _)| path == "/internal/v1/accepting-new")
        .collect::<Vec<_>>();
    assert_eq!(controls.len(), 2);
    assert_eq!(
        controls[0],
        &(
            "POST".into(),
            "/internal/v1/accepting-new".into(),
            Some(json!({"accepting_new":false}))
        )
    );
    assert_eq!(controls[1].2, Some(json!({"accepting_new":true})));
    fake.fail_next(403);
    assert!(client.set_accepting_new(false).await.is_err());
    fake.lose_next_response();
    assert!(client.set_accepting_new(false).await.is_err());
}

struct Disk {
    dir: PathBuf,
    url: String,
}

impl Disk {
    fn new() -> Self {
        let dir = PathBuf::from(".test-state").join(Uuid::new_v4().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let url = format!("sqlite:{}?mode=rwc", dir.join("game.db").display());
        Self { dir, url }
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        for _ in 0..50 {
            match std::fs::remove_dir_all(&self.dir) {
                Ok(()) => return,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        eprintln!("test database cleanup failed: {}", self.dir.display());
    }
}

async fn stage_open(store: &Store, open: OpenMatch) {
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open).await.unwrap();
    tx.commit().await.unwrap();
}

async fn deliver_all(client: &AccountsClient) {
    for _ in 0..8 {
        client.deliver_once(1_000).await.unwrap();
    }
}

#[tokio::test]
async fn acknowledged_forfeit_survives_restart_and_abandon_synthesizes_loss() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let first = client(store.clone(), fake.clone()).await;
    let open = open();
    stage_open(&store, open.clone()).await;
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.seat_outcome(open.local_ref, forfeit()).await.unwrap();
    tx.commit().await.unwrap();
    deliver_all(&first).await;
    let entry = store.ledger(open.local_ref).await.unwrap().unwrap();
    assert!(entry.open.acked && entry.outcomes[0].acked);
    assert!(entry.terminal.is_none());
    store.pool().close().await;
    drop(first);
    let store = Store::connect(&disk.url).await.unwrap();
    store.recover(open.local_ref, false).await.unwrap();
    let second = client(store.clone(), fake.clone()).await;
    deliver_all(&second).await;
    let game = fake.match_state(open.local_ref).unwrap();
    let Some(Terminal::Result(result)) = game.terminal else {
        panic!("abandon did not synthesize result")
    };
    assert_eq!(
        result.placements,
        vec![
            Placement { seat: 0, place: 2 },
            Placement { seat: 1, place: 1 }
        ]
    );
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn committed_terminal_replays_exact_payload_not_abandon_after_restart() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let open = open();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    tx.put_room(&room(&open)).await.unwrap();
    tx.append_action(open.local_ref, &action(1)).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    store.pool().close().await;
    let store = Store::connect(&disk.url).await.unwrap();
    store.recover(open.local_ref, false).await.unwrap();
    let client = client(store.clone(), fake.clone()).await;
    deliver_all(&client).await;
    assert_eq!(
        fake.match_state(open.local_ref).unwrap().terminal,
        Some(Terminal::Result(result()))
    );
    assert!(!fake
        .calls()
        .iter()
        .any(|(_, path, _)| path.ends_with("/abandon")));
    assert_eq!(
        store.actions(open.local_ref).await.unwrap(),
        vec![action(1)]
    );
    store.pool().close().await;
}

#[tokio::test]
async fn lost_result_ack_retries_idempotently_after_restart() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let first = client(store.clone(), fake.clone()).await;
    let open = open();
    stage_open(&store, open.clone()).await;
    first.deliver_once(0).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    fake.lose_next_response();
    assert_eq!(first.deliver_once(0).await.unwrap().retried, 1);
    assert_eq!(fake.result_count(), 1);
    assert!(store.ledger(open.local_ref).await.unwrap().is_some());
    store.pool().close().await;
    let store = Store::connect(&disk.url).await.unwrap();
    let second = client(store.clone(), fake.clone()).await;
    deliver_all(&second).await;
    assert_eq!(fake.result_count(), 1);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|(_, path, _)| path.ends_with("/result"))
            .count(),
        2
    );
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn committed_outcome_is_delivered_after_resume_without_abandon() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let open = open();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.seat_outcome(open.local_ref, forfeit()).await.unwrap();
    tx.commit().await.unwrap();
    store.pool().close().await;
    let store = Store::connect(&disk.url).await.unwrap();
    store.recover(open.local_ref, true).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let client = client(store.clone(), fake.clone()).await;
    deliver_all(&client).await;
    assert_eq!(
        fake.match_state(open.local_ref).unwrap().outcomes,
        vec![forfeit()]
    );
    assert!(!fake
        .calls()
        .iter()
        .any(|(_, path, _)| path.ends_with("/abandon")));
    assert!(store
        .ledger(open.local_ref)
        .await
        .unwrap()
        .unwrap()
        .terminal
        .is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn staged_action_and_ledger_are_invisible_until_commit_and_rollback_together() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let client = client(store.clone(), fake.clone()).await;
    let open = open();
    let mut tx = store.begin().await.unwrap();
    tx.put_room(&room(&open)).await.unwrap();
    tx.append_action(open.local_ref, &action(1)).await.unwrap();
    let _staged = client.open_match(&mut tx, open.clone()).await.unwrap();
    let _staged = client
        .report_result(&mut tx, open.local_ref, result())
        .await
        .unwrap();
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 0);
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    tx.rollback().await.unwrap();
    assert!(store.actions(open.local_ref).await.unwrap().is_empty());
    assert!(store.active_rooms().await.unwrap().is_empty());
    assert!(fake.calls().is_empty());
    store.pool().close().await;
}

#[tokio::test]
async fn fifo_backoff_park_and_terminal_retention() {
    let (store, client, fake) = memory().await;
    let open = open();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.seat_outcome(open.local_ref, forfeit()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    fake.fail_next(503);
    assert_eq!(client.deliver_once(0).await.unwrap().retried, 1);
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 0);
    assert_eq!(client.deliver_once(1).await.unwrap().acknowledged, 1);
    fake.fail_next(422);
    assert_eq!(client.deliver_once(1).await.unwrap().parked, 1);
    assert!(store.is_parked(open.local_ref).await.unwrap());
    assert_eq!(client.deliver_once(1_000).await.unwrap().acknowledged, 0);
    assert!(store.ledger(open.local_ref).await.unwrap().is_some());
    store.unpark(open.local_ref).await.unwrap();
    assert_eq!(client.deliver_once(1_000).await.unwrap().acknowledged, 1);
    assert!(store.ledger(open.local_ref).await.unwrap().is_some());
    fake.fail_next(409);
    let report = client.deliver_once(1_000).await.unwrap();
    assert_eq!((report.acknowledged, report.conflicts), (1, 1));
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    let paths: Vec<_> = fake
        .calls()
        .iter()
        .map(|(_, p, _)| p.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(
        paths,
        [
            open.local_ref.to_string(),
            open.local_ref.to_string(),
            "seat-outcomes".into(),
            "seat-outcomes".into(),
            "result".into()
        ]
    );
}

#[tokio::test]
async fn staging_is_idempotent_and_cannot_overwrite_terminal() {
    let (store, _, _) = memory().await;
    let open = open();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.seat_outcome(open.local_ref, forfeit()).await.unwrap();
    let _staged = tx.seat_outcome(open.local_ref, forfeit()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    assert!(matches!(
        tx.abandon(open.local_ref, AbandonReason::Unrecoverable)
            .await,
        Err(RecordError::Conflict)
    ));
    tx.commit().await.unwrap();
    assert_eq!(
        store
            .ledger(open.local_ref)
            .await
            .unwrap()
            .unwrap()
            .outcomes
            .len(),
        1
    );
}

#[tokio::test]
async fn queue_reject_deletes_ledger_and_timeout_stages_no_contest() {
    let (store, client, fake) = memory().await;
    let mut first = open();
    first.source = MatchSource::Queue;
    first.request_id = Some(Uuid::new_v4());
    fake.fail_next(409);
    assert!(matches!(
        client
            .open_queued_match(first.clone(), Instant::now() + Duration::from_secs(2))
            .await,
        Err(QueuedOpenError::Rejected(409))
    ));
    assert!(store.ledger(first.local_ref).await.unwrap().is_none());
    let mut second = first;
    second.local_ref = Uuid::new_v4();
    fake.lose_next_response();
    assert!(matches!(
        client
            .open_queued_match(second.clone(), Instant::now() + Duration::from_millis(30))
            .await,
        Err(QueuedOpenError::Deadline)
    ));
    let entry = store.ledger(second.local_ref).await.unwrap().unwrap();
    assert!(entry.open.acked);
    assert_eq!(
        entry.terminal.unwrap().item,
        Terminal::Abandon {
            reason: AbandonReason::NoContest
        }
    );
    deliver_all(&client).await;
    assert_eq!(
        fake.match_state(second.local_ref).unwrap().terminal,
        Some(Terminal::Abandon {
            reason: AbandonReason::NoContest
        })
    );
}

#[tokio::test]
async fn queue_open_requires_accounts_ack() {
    let (store, client, fake) = memory().await;
    let mut open = open();
    open.source = MatchSource::Queue;
    open.request_id = Some(Uuid::new_v4());
    let opened = client
        .open_queued_match(open.clone(), Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert!(opened.rated_at_open);
    assert!(
        store
            .ledger(open.local_ref)
            .await
            .unwrap()
            .unwrap()
            .open
            .acked
    );
    assert!(fake.match_state(open.local_ref).is_some());
}

fn claims() -> AccessClaims {
    AccessClaims {
        iss: ISSUER.into(),
        sub: Uuid::new_v4(),
        sid: Uuid::new_v4(),
        aud: "stratego".into(),
        kind: AccountKind::Full,
        name: "Dante".into(),
        flag: Some("US".into()),
        iat: 10_000,
        exp: 10_600,
        kv: 1,
    }
}

fn verifier(issuer: &FakeIssuer) -> TokenVerifier {
    let verifier = TokenVerifier::new(ISSUER, "stratego");
    verifier.replace_jwks(issuer.jwks()).unwrap();
    verifier
}

#[test]
fn offline_eddsa_verifier_enforces_audience_expiry_keys_and_lifetime() {
    let issuer = FakeIssuer::new(ISSUER);
    let verifier = verifier(&issuer);
    let claims = claims();
    let token = issuer.issue(&claims);
    assert_eq!(verifier.verify(&token, 10_001).unwrap().id, claims.sub);
    assert!(matches!(
        verifier.verify(&token, 10_600),
        Err(AuthError::InvalidToken)
    ));
    assert!(matches!(
        TokenVerifier::new(ISSUER, "stratego").verify(&token, 10_001),
        Err(AuthError::UnknownKey)
    ));
    let mut bad = claims.clone();
    bad.aud = "accounts".into();
    assert!(verifier.verify(&issuer.issue(&bad), 10_001).is_err());
    bad = claims.clone();
    bad.exp += 1;
    assert!(verifier.verify(&issuer.issue(&bad), 10_001).is_err());
    bad = claims.clone();
    bad.iss = "https://evil.invalid".into();
    assert!(verifier.verify(&issuer.issue(&bad), 10_001).is_err());
    bad = claims.clone();
    bad.iat += 400;
    bad.exp += 400;
    assert!(verifier.verify(&issuer.issue(&bad), 10_001).is_err());
    let forged = format!(
        "{}.{}.AAAA",
        token.split('.').next().unwrap(),
        token.split('.').nth(1).unwrap()
    );
    assert!(verifier.verify(&forged, 10_001).is_err());
    let other = FakeIssuer::new(ISSUER);
    assert!(verifier.verify(&other.issue(&claims), 10_001).is_err());
    let mut wrong_alg = issuer.jwks();
    wrong_alg.keys[0].alg = Some("HS256".into());
    assert!(matches!(
        verifier.replace_jwks(wrong_alg),
        Err(AuthError::InvalidJwks)
    ));
    assert!(verifier.verify(&token, 10_001).is_ok());
}

#[test]
fn denylist_snapshot_revocation_key_removal_and_unknown_cursor_fail_closed() {
    let issuer = FakeIssuer::new(ISSUER);
    let verifier = verifier(&issuer);
    let claims = claims();
    let token = issuer.issue(&claims);
    let snapshot = |seq| EventEnvelope {
        seq,
        event: AccountsEvent::Snapshot {
            revoked_sids: vec![],
            suspended_accounts: vec![],
            keys: issuer.jwks(),
        },
    };
    verifier.apply_event(&snapshot(7), 10_001).unwrap();
    let player = verifier.verify(&token, 10_001).unwrap();
    let revoked = EventEnvelope {
        seq: 8,
        event: AccountsEvent::Revoked {
            sid: claims.sid,
            until: 10_901,
        },
    };
    verifier.apply_event(&revoked, 10_001).unwrap();
    assert!(matches!(
        verifier.verify(&token, 10_001),
        Err(AuthError::Revoked)
    ));
    assert!(TokenVerifier::closes_player(
        &revoked.event,
        &player,
        10_700
    ));
    verifier.apply_event(&snapshot(8), 10_001).unwrap();
    verifier
        .apply_event(
            &EventEnvelope {
                seq: 9,
                event: AccountsEvent::Suspended {
                    account_id: claims.sub,
                },
            },
            10_001,
        )
        .unwrap();
    assert!(matches!(
        verifier.verify(&token, 10_001),
        Err(AuthError::Revoked)
    ));
    verifier
        .apply_event(
            &EventEnvelope {
                seq: 10,
                event: AccountsEvent::Unsuspended {
                    account_id: claims.sub,
                },
            },
            10_001,
        )
        .unwrap();
    assert!(verifier.verify(&token, 10_001).is_ok());
    assert!(verifier
        .apply_event(
            &EventEnvelope {
                seq: 12,
                event: AccountsEvent::CancelRoom {
                    request_id: Uuid::new_v4()
                }
            },
            10_001
        )
        .unwrap());
    verifier.require_snapshot().unwrap();
    assert!(matches!(
        verifier.apply_event(
            &EventEnvelope {
                seq: 13,
                event: AccountsEvent::CancelRoom {
                    request_id: Uuid::new_v4()
                }
            },
            10_001
        ),
        Err(AuthError::NeedsSnapshot)
    ));
    assert!(matches!(
        verifier.verify(&token, 10_001),
        Err(AuthError::NeedsSnapshot)
    ));
    verifier.apply_event(&snapshot(12), 10_001).unwrap();
    let removed = EventEnvelope {
        seq: 13,
        event: AccountsEvent::KeysChanged {
            removed: vec![issuer.kid.clone()],
        },
    };
    verifier.apply_event(&removed, 10_001).unwrap();
    assert!(matches!(
        verifier.verify(&token, 10_001),
        Err(AuthError::UnknownKey)
    ));
    assert!(TokenVerifier::closes_player(
        &removed.event,
        &player,
        10_001
    ));
    verifier.replace_jwks(issuer.jwks()).unwrap();
    assert!(matches!(
        verifier.verify(&token, 10_001),
        Err(AuthError::UnknownKey)
    ));
}

#[test]
fn hello_is_first_frame_only_and_has_strict_five_second_deadline() {
    let issuer = FakeIssuer::new(ISSUER);
    let verifier = verifier(&issuer);
    let token = issuer.issue(&claims());
    let frame = json!({"type": "Hello", "token": token}).to_string();
    let now = Instant::now();
    let mut auth = HelloAuth::new(now);
    assert!(auth
        .receive_frame(
            now + Duration::from_millis(4_999),
            &frame,
            &verifier,
            10_001
        )
        .is_ok());
    assert!(auth.receive_frame(now, &frame, &verifier, 10_001).is_err());
    assert!(HelloAuth::new(now)
        .receive_frame(now + Duration::from_secs(5), &frame, &verifier, 10_001)
        .is_err());
    let mut invalid = HelloAuth::new(now);
    assert!(invalid
        .receive_frame(now, "{\"type\":\"Move\"}", &verifier, 10_001)
        .is_err());
    assert!(invalid
        .receive_frame(now, &frame, &verifier, 10_001)
        .is_err());
}

#[test]
fn health_unknown_startup_first_failure_before_debounce_and_recovery_credit() {
    let mut health = HealthMachine::new(0);
    assert_eq!(health.status(0), Health::Unknown);
    assert!(!health.penalties_allowed(0));
    health.observe_poll(0, 0, true);
    assert!(health.penalties_allowed(1));
    health.observe_poll(95, 95, false);
    assert_eq!(health.status(96), Health::Unknown); // A stale poller is stricter than Failing.
    let mut health = HealthMachine::new(0);
    health.observe_poll(90, 90, true);
    health.observe_poll(95, 95, false);
    assert_eq!(health.status(101), Health::Failing { since: 95 });
    assert!(!health.penalties_allowed(101)); // deadline T=100; before polls two and three
    health.observe_poll(105, 105, false);
    health.observe_poll(110, 110, false);
    assert_eq!(health.status(110), Health::Degraded { since: 95 });
    health.observe_poll(112, 113, true);
    assert_eq!(health.status(113), Health::Up);
    let credit = clock_credit(90, 10, 113, health.intervals(113));
    assert_eq!(credit.credited_secs, 18);
    assert_eq!(credit.deadline, 113 + 43_200);
}

#[test]
fn stalled_or_slow_poller_cannot_allow_penalties() {
    let mut health = HealthMachine::new(0);
    health.observe_poll(0, 1, true);
    assert!(health.penalties_allowed(25));
    assert_eq!(health.status(26), Health::Unknown);
    assert!(!health.penalties_allowed(27));
    health.observe_poll(30, 36, true); // A 2xx after the five-second timeout is a failure.
    assert!(!health.penalties_allowed(36));
    health.observe_poll(40, 41, true);
    assert!(health.penalties_allowed(41));
    assert_eq!(
        health.intervals(41).last().unwrap(),
        &Unavailability {
            from_at: 26,
            to_at: Some(41)
        }
    );
}

#[test]
fn union_clock_credit_merges_overlaps_clips_turn_and_applies_reconnect_window() {
    let intervals = [
        Unavailability {
            from_at: 10 * 3600,
            to_at: Some(12 * 3600),
        },
        Unavailability {
            from_at: 11 * 3600,
            to_at: Some(13 * 3600),
        },
    ];
    let credit = clock_credit(0, 3 * 86400, 14 * 3600, &intervals);
    assert_eq!(credit.credited_secs, 3 * 3600);
    assert_eq!(credit.deadline, 3 * 86400 + 3 * 3600);
    let credit = clock_credit(12 * 3600, 1, 14 * 3600, &intervals);
    assert_eq!(credit.credited_secs, 3600);
    assert_eq!(credit.deadline, 25 * 3600);
    let open = [Unavailability {
        from_at: -100,
        to_at: None,
    }];
    assert_eq!(clock_credit(100, 50, 200, &open).credited_secs, 100);
}

#[tokio::test]
async fn event_cursor_and_denylist_cache_survive_cold_start_offline() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let bots = vec![BotProfile {
        strategy: "commander".into(),
        strategy_version: "1".into(),
        account_id: Uuid::new_v4(),
        name: "Commander-ST".into(),
    }];
    fake.set_bots(bots.clone());
    let client = client(store.clone(), fake.clone()).await;
    assert_eq!(client.refresh_bots().await.unwrap(), bots);
    let claims = claims();
    let token = fake.issuer.issue(&claims);
    client
        .apply_event(
            EventEnvelope {
                seq: 1,
                event: AccountsEvent::Snapshot {
                    revoked_sids: vec![RevokedSession {
                        sid: claims.sid,
                        until: 10_900,
                    }],
                    suspended_accounts: vec![],
                    keys: fake.issuer.jwks(),
                },
            },
            10_001,
        )
        .await
        .unwrap();
    store.pool().close().await;
    let store = Store::connect(&disk.url).await.unwrap();
    let restarted = AccountsClient::with_transport(ISSUER, "stratego", store.clone(), fake, 10_001)
        .await
        .unwrap();
    assert!(matches!(
        restarted.verify_at(&token, 10_001),
        Err(AuthError::Revoked)
    ));
    assert_eq!(restarted.verifier().state().unwrap().seq, Some(1));
    assert_eq!(restarted.bots().await.unwrap(), bots);
    assert_eq!(restarted.status_at(10_001), Health::Unknown);
    store.pool().close().await;
}

#[tokio::test]
async fn sorry_locked_placements_survive_abandon_synthesis() {
    let (store, client, fake) = memory().await;
    let mut open = open();
    open.seats = (0..4)
        .map(|seat| Seat {
            seat,
            account_id: Uuid::new_v4(),
            bot: false,
        })
        .collect();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    for (seat, place) in [(0, 1), (1, 2)] {
        let _staged = tx
            .seat_outcome(
                open.local_ref,
                SeatOutcome {
                    seat,
                    kind: OutcomeKind::Finished,
                    place: Some(place),
                    at: 5,
                },
            )
            .await
            .unwrap();
    }
    let _staged = tx
        .seat_outcome(
            open.local_ref,
            SeatOutcome {
                seat: 2,
                kind: OutcomeKind::Disconnect,
                place: None,
                at: 10,
            },
        )
        .await
        .unwrap();
    let _staged = tx
        .abandon(open.local_ref, AbandonReason::Unrecoverable)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    deliver_all(&client).await;
    let Some(Terminal::Result(result)) = fake.match_state(open.local_ref).unwrap().terminal else {
        panic!()
    };
    assert_eq!(
        result
            .placements
            .iter()
            .map(|p| p.place)
            .collect::<Vec<_>>(),
        vec![1, 2, 4, 3]
    );
}

/// Subprocess entry point: it loops real FULL-synchronous SQLite commits until
/// the parent force-kills it. Each commit contains a game action and terminal.
#[tokio::test]
async fn crash_child() {
    use tokio::io::AsyncWriteExt;
    let Ok(url) = std::env::var("GAME_ACCOUNTS_CRASH_DB") else {
        return;
    };
    let store = Store::connect(&url).await.unwrap();
    let mut stdout = tokio::io::stdout();
    stdout.write_all(b"COMMIT_LOOP_READY\n").await.unwrap();
    stdout.flush().await.unwrap();
    loop {
        let open = open();
        let mut tx = store.begin().await.unwrap();
        tx.put_room(&room(&open)).await.unwrap();
        tx.append_action(open.local_ref, &action(1)).await.unwrap();
        let _staged = tx.open_match(open.clone()).await.unwrap();
        let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn force_kill_during_commit_loop_preserves_action_ledger_atomicity() {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let disk = Disk::new();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_child", "--nocapture"])
        .env("GAME_ACCOUNTS_CRASH_DB", &disk.url)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(line) = output.next_line().await.unwrap() {
            if line.contains("COMMIT_LOOP_READY") {
                return;
            }
        }
        panic!("child did not start");
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    let store = Store::connect(&disk.url).await.unwrap();
    let rooms = store.active_rooms().await.unwrap();
    assert!(
        !rooms.is_empty(),
        "commit loop must persist at least one baseline commit"
    );
    let ledger_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts_ledger")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(ledger_count as usize, rooms.len());
    for room in rooms {
        assert_eq!(
            store.actions(room.local_ref).await.unwrap(),
            vec![action(1)]
        );
        assert_eq!(
            store
                .ledger(room.local_ref)
                .await
                .unwrap()
                .unwrap()
                .terminal
                .unwrap()
                .item,
            Terminal::Result(result())
        );
    }
    store.pool().close().await;
}

#[tokio::test]
async fn health_poller_runs_independently_and_background_handle_stops_tasks() {
    let (_, client, fake) = memory().await;
    let tasks = client.start();
    tokio::time::timeout(Duration::from_secs(3), async {
        while client.status() != Health::Up {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(client.penalties_allowed());
    assert!(fake
        .calls()
        .iter()
        .any(|(_, path, _)| path == "/internal/v1/health"));
    drop(tasks);
    assert!(unix_now() > 0);
}

#[tokio::test]
async fn acknowledged_active_matches_cannot_starve_new_delivery() {
    let (store, client, fake) = memory().await;
    let mut tx = store.begin().await.unwrap();
    for index in 1..=129 {
        let mut open = open();
        open.local_ref = Uuid::from_u128(index);
        let _staged = tx.open_match(open).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 128);
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 1);
    let mut new = open();
    new.local_ref = Uuid::from_u128(u128::MAX);
    stage_open(&store, new.clone()).await;
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 1);
    assert!(fake.match_state(new.local_ref).is_some());
}

#[tokio::test]
async fn durable_clock_history_includes_server_downtime_and_cold_start_unknown() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let first = AccountsClient::with_transport(ISSUER, "stratego", store.clone(), fake.clone(), 10)
        .await
        .unwrap();
    store.record_alive(60).await.unwrap();
    store.record_shutdown(90).await.unwrap();
    store.pool().close().await;
    drop(first);
    let store = Store::connect(&disk.url).await.unwrap();
    let second = AccountsClient::with_transport(ISSUER, "stratego", store.clone(), fake, 120)
        .await
        .unwrap();
    assert_eq!(second.status_at(125), Health::Unknown);
    let intervals = second.clock_intervals(125).await.unwrap();
    assert!(intervals.contains(&Unavailability {
        from_at: 90,
        to_at: Some(120)
    }));
    let mut clock = GameClock {
        local_ref: Uuid::new_v4(),
        seat: 0,
        turn_rev: 1,
        turn_started_at: 50,
        period_secs: 86_400,
        credited_secs: 0,
        deadline: 86_450,
    };
    let mut tx = store.begin().await.unwrap();
    tx.credit_clock(&mut clock, 125, &intervals).await.unwrap();
    tx.commit().await.unwrap();
    // The persisted Unknown interval runs 10..now. It overlaps server downtime;
    // the player receives 75 seconds once, not 30 + 75.
    assert_eq!(clock.credited_secs, 75);
    assert_eq!(store.clock(clock.local_ref, 0).await.unwrap(), Some(clock));
    store.pool().close().await;
}

#[tokio::test]
async fn internal_http_transport_carries_credential_and_preserves_non_json_error_status() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 4096];
        let length = socket.read(&mut buffer).await.unwrap();
        let request = String::from_utf8_lossy(&buffer[..length]).to_ascii_lowercase();
        assert!(request.contains("authorization: bearer test-game-credential"));
        assert!(request.starts_with("post /internal/v1/matches/"));
        socket.write_all(b"HTTP/1.1 422 Unprocessable Entity\r\nContent-Length: 3\r\nConnection: close\r\n\r\nbad").await.unwrap();
    });
    let transport =
        HttpTransport::new(&format!("http://{address}"), "test-game-credential".into()).unwrap();
    let response = transport
        .request(
            "POST",
            "/internal/v1/matches/test/result",
            Some(json!({"payload": {}})),
        )
        .await
        .unwrap();
    assert_eq!(response.status, 422);
    server.await.unwrap();
}

#[tokio::test]
async fn named_service_sse_payloads_reconcile_real_http_stream_without_json_tags() {
    use futures_util::StreamExt;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    let fake = FakeAccounts::default();
    let claims = claims();
    let token = fake.issuer.issue(&claims);
    let sid = claims.sid;
    let account = claims.sub;
    let revoked = serde_json::to_value(RevokedSession { sid, until: 10_900 }).unwrap();
    let request_id = Uuid::new_v4();
    let frames = [
        format!("event: Snapshot\nid: 41\ndata: {}\n\n", json!({"revoked_sids": [], "suspended_accounts": [], "keys": fake.issuer.jwks()})),
        format!("event: Revoked\ndata: {}\n\n", json!({"kind": "sid", "subject": sid, "until": revoked["until"]})),
        format!("event: CreateRoom\ndata: {}\n\n", json!({"request_id": request_id, "pool": "stratego:1v1", "variant": "stratego", "rated": true,
            "rules_version": "1", "seats": [{"seat": 0, "account_id": account}], "join_deadline": "1970-01-01T03:00:00Z",
            "start": "on_join", "time_control": {"realtime": {"turn_secs": 60}}})),
        format!("event: ProfileChanged\nid: 45\ndata: {}\n\n", json!({"account_id": account})),
        format!("event: Revoked\ndata: {}\n\n", json!({"kind": "key", "subject": fake.issuer.kid, "until": null})),
    ].concat();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buffer = vec![0; 4096];
        let length = socket.read(&mut buffer).await.unwrap();
        let request = String::from_utf8_lossy(&buffer[..length]).to_ascii_lowercase();
        assert!(request.contains("authorization: bearer wire-test"));
        assert!(request.contains("last-event-id: 40"));
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", frames.len()).as_bytes()).await.unwrap();
        for chunk in frames.as_bytes().chunks(17) {
            socket.write_all(chunk).await.unwrap();
        }
    });
    let transport =
        Arc::new(HttpTransport::new(&format!("http://{address}"), "wire-test".into()).unwrap());
    let store = Store::connect("sqlite::memory:").await.unwrap();
    let client =
        AccountsClient::with_transport(ISSUER, "stratego", store, transport.clone(), 10_001)
            .await
            .unwrap();
    let mut stream = transport.events(Some(40)).await.unwrap();
    let snapshot = stream.next().await.unwrap().unwrap();
    assert_eq!(snapshot.seq, 41);
    client.apply_event(snapshot, 10_001).await.unwrap();
    let player = client.verify_at(&token, 10_001).unwrap();
    let revoked = stream.next().await.unwrap().unwrap();
    assert_eq!(revoked.seq, 0);
    assert!(matches!(revoked.event, AccountsEvent::Revoked { sid: value, .. } if value == sid));
    client.apply_event(revoked, 10_001).await.unwrap();
    assert!(matches!(
        client.verify_at(&token, 10_001),
        Err(AuthError::Revoked)
    ));
    let created = stream.next().await.unwrap().unwrap();
    assert!(
        matches!(&created.event, AccountsEvent::CreateRoom { seats, variant, rated: true, .. } if seats[0].account_id == account && variant == "stratego")
    );
    client.apply_event(created, 10_001).await.unwrap();
    assert_eq!(client.verifier().state().unwrap().seq, Some(41));
    client
        .apply_event(stream.next().await.unwrap().unwrap(), 10_001)
        .await
        .unwrap();
    assert_eq!(client.verifier().state().unwrap().seq, Some(45));
    let removed = stream.next().await.unwrap().unwrap();
    assert!(TokenVerifier::closes_player(
        &removed.event,
        &player,
        10_001
    ));
    client.apply_event(removed, 10_001).await.unwrap();
    assert!(!client.verifier().admitted_player_allowed(&player, 10_001));
    assert_eq!(client.verifier().state().unwrap().seq, Some(45));
    server.await.unwrap();
}

#[test]
fn match_wire_uses_service_rfc3339_timestamps_variant_and_extra() {
    let mut open = open();
    open.source = MatchSource::Room;
    let (_, _, payload) =
        game_accounts::client::delivery_request(open.local_ref, &DeliveryItem::Open(open.clone()))
            .unwrap();
    assert_eq!(payload["source"], "room");
    assert_eq!(payload["variant"], "stratego");
    let (_, _, payload) =
        game_accounts::client::delivery_request(open.local_ref, &DeliveryItem::Outcome(forfeit()))
            .unwrap();
    chrono::DateTime::parse_from_rfc3339(payload["at"].as_str().unwrap()).unwrap();
    let (_, _, payload) = game_accounts::client::delivery_request(
        open.local_ref,
        &DeliveryItem::Terminal(Terminal::Result(result())),
    )
    .unwrap();
    chrono::DateTime::parse_from_rfc3339(payload["payload"]["ended_at"].as_str().unwrap()).unwrap();
    assert_eq!(payload["payload"]["extra"], result().extra);
    assert!(payload["payload"].get("stats").is_none());
}

#[tokio::test]
async fn failed_commit_cannot_publish_staged_terminal_or_action() {
    let (store, client, fake) = memory().await;
    sqlx::query("CREATE TABLE failing_commit(parent TEXT REFERENCES game_rooms(local_ref) DEFERRABLE INITIALLY DEFERRED)")
        .execute(store.pool()).await.unwrap();
    let open = open();
    let mut tx = store.begin().await.unwrap();
    tx.put_room(&room(&open)).await.unwrap();
    tx.append_action(open.local_ref, &action(1)).await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    sqlx::query("INSERT INTO failing_commit(parent) VALUES('nonexistent')")
        .execute(tx.connection())
        .await
        .unwrap();
    assert!(tx.commit().await.is_err());
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    assert!(store.actions(open.local_ref).await.unwrap().is_empty());
    assert_eq!(client.deliver_once(1_000).await.unwrap().acknowledged, 0);
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn http_2xx_before_ack_commit_is_resent_after_reopen() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let first = client(store.clone(), fake.clone()).await;
    let open = open();
    stage_open(&store, open.clone()).await;
    first.deliver_once(0).await.unwrap();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    let item = store
        .ledger(open.local_ref)
        .await
        .unwrap()
        .unwrap()
        .next_item()
        .unwrap();
    let (method, path, body) =
        game_accounts::client::delivery_request(open.local_ref, &item).unwrap();
    assert_eq!(
        fake.request(method, &path, Some(body))
            .await
            .unwrap()
            .status,
        200
    );
    // Crash boundary: the 2xx was observed, but no acknowledgment was written.
    store.pool().close().await;
    let store = Store::connect(&disk.url).await.unwrap();
    let second = client(store.clone(), fake.clone()).await;
    deliver_all(&second).await;
    assert_eq!(fake.result_count(), 1);
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|(_, path, _)| path.ends_with("/result"))
            .count(),
        2
    );
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    store.pool().close().await;
}

#[tokio::test]
async fn lost_turn_update_is_cached_monotonic_and_healed_then_removed_at_terminal_ack() {
    let (store, client, fake) = memory().await;
    let open = open();
    stage_open(&store, open.clone()).await;
    client.deliver_once(0).await.unwrap();
    let latest = TurnState {
        rev: 2,
        to_move: vec![1],
        deadline: Some(10_600),
    };
    fake.fail_next(503);
    assert!(client.turn(open.local_ref, latest.clone()).await.is_err());
    client
        .turn(
            open.local_ref,
            TurnState {
                rev: 1,
                to_move: vec![0],
                deadline: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store.cached_turns().await.unwrap(),
        vec![(open.local_ref, latest)]
    );
    client.resend_turn_snapshots().await.unwrap();
    let revisions: Vec<_> = fake
        .calls()
        .iter()
        .filter(|(_, path, _)| path.ends_with("/turn"))
        .map(|(_, _, body)| body.as_ref().unwrap()["rev"].as_u64().unwrap())
        .collect();
    assert_eq!(revisions, vec![2, 2]);
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    deliver_all(&client).await;
    assert!(store.cached_turns().await.unwrap().is_empty());
}

#[tokio::test]
async fn interrupted_queue_open_recovers_as_no_contest_not_a_late_open() {
    let (store, client, fake) = memory().await;
    let mut open = open();
    open.source = MatchSource::Queue;
    open.request_id = Some(Uuid::new_v4());
    fake.lose_next_response();
    let starting = client.clone();
    let pending = open.clone();
    let task = tokio::spawn(async move {
        starting
            .open_queued_match(pending, Instant::now() + Duration::from_secs(60))
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if fake.match_state(open.local_ref).is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(store.ledger_entries().await.unwrap()[0].1.queued_waiting);
    store.recover(open.local_ref, true).await.unwrap();
    deliver_all(&client).await;
    assert_eq!(
        fake.match_state(open.local_ref).unwrap().terminal,
        Some(Terminal::Abandon {
            reason: AbandonReason::NoContest
        })
    );
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|(method, _, _)| method == "PUT")
            .count(),
        1
    );
}

#[tokio::test]
async fn cached_jwks_without_snapshot_cannot_admit() {
    let (_, client, fake) = memory().await;
    client.refresh_jwks().await.unwrap();
    let token = fake.issuer.issue(&claims());
    assert!(matches!(
        client.verify_at(&token, 10_001),
        Err(AuthError::NeedsSnapshot)
    ));
    client
        .apply_event(
            EventEnvelope {
                seq: 0,
                event: AccountsEvent::Snapshot {
                    revoked_sids: vec![],
                    suspended_accounts: vec![],
                    keys: fake.issuer.jwks(),
                },
            },
            10_001,
        )
        .await
        .unwrap();
    assert!(client.verify_at(&token, 10_001).is_ok());
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database in GAME_ACCOUNTS_TEST_POSTGRES"]
async fn postgres_staging_and_action_rollback_use_the_same_transaction() {
    let url = std::env::var("GAME_ACCOUNTS_TEST_POSTGRES")
        .expect("set GAME_ACCOUNTS_TEST_POSTGRES to an isolated database");
    assert!(url.starts_with("postgres:") || url.starts_with("postgresql:"));
    let store = Store::connect(&url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let client = client(store.clone(), fake.clone()).await;
    let open = open();
    let mut tx = store.begin().await.unwrap();
    tx.put_room(&room(&open)).await.unwrap();
    tx.append_action(open.local_ref, &action(1)).await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    assert!(store.actions(open.local_ref).await.unwrap().is_empty());
    let mut tx = store.begin().await.unwrap();
    tx.put_room(&room(&open)).await.unwrap();
    tx.append_action(open.local_ref, &action(1)).await.unwrap();
    let _staged = tx.open_match(open.clone()).await.unwrap();
    let _staged = tx.report_result(open.local_ref, result()).await.unwrap();
    tx.commit().await.unwrap();
    deliver_all(&client).await;
    assert_eq!(fake.result_count(), 1);
    assert!(store.ledger(open.local_ref).await.unwrap().is_none());
    let mut tx = store.begin().await.unwrap();
    sqlx::query("DELETE FROM game_actions WHERE local_ref=$1")
        .bind(open.local_ref.to_string())
        .execute(tx.connection())
        .await
        .unwrap();
    sqlx::query("DELETE FROM game_rooms WHERE local_ref=$1")
        .bind(open.local_ref.to_string())
        .execute(tx.connection())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    store.pool().close().await;
}

fn history(account: Uuid) -> HistoryReport {
    HistoryReport {
        schema: HISTORY_SCHEMA,
        started_at: Some(10),
        ended_at: 20,
        duration_secs: 10,
        moves: 4,
        end: HistoryEnd::Completed,
        rated: false,
        pool: "stratego:casual".into(),
        variant: "stratego".into(),
        rules_version: "2".into(),
        engine_build: "test".into(),
        score_order: None,
        seats: vec![
            HistorySeat {
                seat: 0,
                account_id: Some(account),
                kind: HistorySeatKind::Full,
                display_name: Some("Ada".into()),
                bot: None,
                result: SeatResult::Win,
                place: Some(1),
                end: SeatEnd::OpponentForfeit,
                score: None,
                scores: Default::default(),
                side: Some("South".into()),
                facets: Default::default(),
            },
            HistorySeat {
                seat: 1,
                account_id: None,
                kind: HistorySeatKind::Anonymous,
                display_name: Some("Guest 7".into()),
                bot: None,
                result: SeatResult::Loss,
                place: Some(2),
                end: SeatEnd::Forfeit,
                score: None,
                scores: Default::default(),
                side: Some("North".into()),
                facets: Default::default(),
            },
        ],
        metadata: json!({"end_reason": "resigned"}),
        facets: Default::default(),
        replay: ReplayRef::for_bundle(&ReplayBundle {
            replay_format: 1,
            rules_rev: 2,
            engine_build: "test".into(),
            bundle: "opaque".into(),
            finished_at: 20,
        }),
    }
}

#[tokio::test]
async fn history_is_staged_transactionally_and_delivered_exactly_once_with_retries() {
    let (store, client, fake) = memory().await;
    let id = Uuid::new_v4();
    let report = history(Uuid::new_v4());
    assert_eq!(report.replay.sha256.as_ref().map(String::len), Some(64));
    assert_eq!(report.replay.bytes, Some(6));
    // Rolled back staging publishes nothing.
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.report_history(id, &report).await.unwrap();
    tx.rollback().await.unwrap();
    assert!(store.history_report(id).await.unwrap().is_none());
    // No match ledger entry is needed (e.g. an anonymous opponent).
    let mut tx = store.begin().await.unwrap();
    let _staged = client.report_history(&mut tx, id, &report).await.unwrap();
    let _staged = tx.report_history(id, &report).await.unwrap();
    let mut changed = report.clone();
    changed.moves = 5;
    assert!(matches!(
        tx.report_history(id, &changed).await,
        Err(RecordError::Conflict)
    ));
    tx.commit().await.unwrap();
    // Accounts down: back off, keep the report.
    fake.fail_next(503);
    assert_eq!(client.deliver_once(0).await.unwrap().retried, 1);
    assert_eq!(client.deliver_once(0).await.unwrap().acknowledged, 0);
    assert!(store.history_report(id).await.unwrap().is_some());
    // Lost response after Accounts stored it: the retry is a harmless duplicate.
    fake.lose_next_response();
    assert_eq!(client.deliver_once(10).await.unwrap().retried, 1);
    assert_eq!(fake.history_count(), 1);
    assert_eq!(client.deliver_once(1_000).await.unwrap().acknowledged, 1);
    assert!(store.history_report(id).await.unwrap().is_none());
    assert_eq!(fake.history(id).unwrap(), report);
    assert_eq!(fake.history_count(), 1);
    // A rejected report is parked until an operator releases it.
    let parked = Uuid::new_v4();
    let mut tx = store.begin().await.unwrap();
    let _staged = tx.report_history(parked, &report).await.unwrap();
    tx.commit().await.unwrap();
    fake.fail_next(422);
    assert_eq!(client.deliver_once(1_000).await.unwrap().parked, 1);
    assert!(store.is_history_parked(parked).await.unwrap());
    assert_eq!(client.deliver_once(5_000).await.unwrap().acknowledged, 0);
    store.unpark_history(parked).await.unwrap();
    assert_eq!(client.deliver_once(5_000).await.unwrap().acknowledged, 1);
    let paths = fake
        .calls()
        .iter()
        .filter(|(_, p, _)| p.starts_with("/internal/v1/history/"))
        .count();
    assert_eq!(paths, 5);
    // Invalid abandoned results never reach the wire.
    let mut invalid = report.clone();
    invalid.end = HistoryEnd::Abandoned;
    let mut tx = store.begin().await.unwrap();
    assert!(tx.report_history(Uuid::new_v4(), &invalid).await.is_err());
}

async fn accounts_says(client: &AccountsClient, seq: u64, event: AccountsEvent) {
    let envelope = EventEnvelope { seq, event };
    client.apply_event(envelope, 10_001).await.unwrap();
}

fn snapshot(fake: &FakeAccounts, gone: &[Uuid]) -> AccountsEvent {
    AccountsEvent::Snapshot {
        revoked_sids: vec![],
        suspended_accounts: gone.to_vec(),
        keys: fake.issuer.jwks(),
    }
}

/// Two players of one game, and what each link does to the other.
async fn share_lifecycle(store: &Store, client: &AccountsClient, fake: &FakeAccounts) {
    let (game, ann, ben) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    accounts_says(client, 1, snapshot(fake, &[])).await;
    assert_eq!(store.replay_share(game, ann).await.unwrap(), None);

    let (first, again) = tokio::join!(
        store.share_replay(game, ann, 1),
        store.share_replay(game, ann, 2)
    );
    let first = first.unwrap();
    assert_eq!(first, again.unwrap(), "pressing twice gives one link");
    assert_eq!(first.token.len(), SHARE_TOKEN_LEN);
    assert_eq!(
        store.replay_share(game, ann).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        ShareState::from(Some(first.clone())).url,
        Some(format!("/shared/{}", first.token))
    );
    let bens = store.share_replay(game, ben, 3).await.unwrap();
    assert_ne!(bens.token, first.token);

    // Each account's list has its own links only, from every game it shared.
    let other_game = Uuid::new_v4();
    let other = store.share_replay(other_game, ann, 3).await.unwrap();
    let list = |id| async move { ShareList::from(store.replay_shares(id).await.unwrap()).shares };
    let path = |share: &ReplayShare| format!("/shared/{}", share.token);
    assert_eq!(
        list(ann).await,
        [(game, path(&first)), (other_game, path(&other))].into()
    );
    assert_eq!(list(ben).await, [(game, path(&bens))].into());
    assert!(list(Uuid::new_v4()).await.is_empty());
    store.stop_sharing_replay(other_game, ann).await.unwrap();

    store.stop_sharing_replay(game, ann).await.unwrap();
    assert!(list(ann).await.is_empty());
    store.stop_sharing_replay(game, ann).await.unwrap();
    assert_eq!(client.shared_replay(&first.token).await.unwrap(), None);
    assert_eq!(
        client.shared_replay(&bens.token).await.unwrap(),
        Some(bens.clone())
    );

    let second = store.share_replay(game, ann, 4).await.unwrap();
    assert_ne!(second.token, first.token, "an old link never comes back");
    assert_eq!(client.shared_replay(&first.token).await.unwrap(), None);
    assert_eq!(
        client.shared_replay(&second.token).await.unwrap(),
        Some(second.clone())
    );
    for wrong in [
        String::new(),
        game.to_string(),
        second.token.to_uppercase().replace(char::is_numeric, "A"),
        format!("{}0", second.token),
        "' OR 1=1 --".to_owned(),
        "0".repeat(SHARE_TOKEN_LEN),
    ] {
        assert_eq!(client.shared_replay(&wrong).await.unwrap(), None, "{wrong}");
    }

    // Ann deletes her account. Ben's link is his own.
    let deleted = AccountsEvent::Suspended { account_id: ann };
    accounts_says(client, 0, deleted).await;
    assert_eq!(client.shared_replay(&second.token).await.unwrap(), None);
    assert_eq!(client.shared_replay(&bens.token).await.unwrap(), Some(bens));
}

#[tokio::test]
async fn replay_links_belong_to_one_player_and_end_when_stopped_or_deleted() {
    let (store, client, fake) = memory().await;
    share_lifecycle(&store, &client, &fake).await;
}

#[tokio::test]
#[ignore = "requires an isolated PostgreSQL database in GAME_ACCOUNTS_TEST_POSTGRES"]
async fn postgres_replay_links_follow_the_same_rules() {
    let url = std::env::var("GAME_ACCOUNTS_TEST_POSTGRES")
        .expect("set GAME_ACCOUNTS_TEST_POSTGRES to an isolated database");
    let store = Store::connect(&url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let client = client(store.clone(), fake.clone()).await;
    share_lifecycle(&store, &client, &fake).await;
    store.pool().close().await;
}

#[tokio::test]
async fn replay_links_survive_an_accounts_outage_but_not_a_missed_deletion() {
    let disk = Disk::new();
    let store = Store::connect(&disk.url).await.unwrap();
    let fake = Arc::new(FakeAccounts::default());
    let (game, ann) = (Uuid::new_v4(), Uuid::new_v4());
    let share = store.share_replay(game, ann, 1).await.unwrap();
    let before = client(store.clone(), fake.clone()).await;
    assert_eq!(
        before.shared_replay(&share.token).await.unwrap(),
        None,
        "nothing is known about any account yet"
    );
    accounts_says(&before, 500, snapshot(&fake, &[])).await;
    before.verifier().require_snapshot().unwrap();
    assert_eq!(
        before.shared_replay(&share.token).await.unwrap(),
        Some(share.clone()),
        "accounts cannot be reached"
    );
    store.pool().close().await;

    // The game restarts while accounts is still away.
    let store = Store::connect(&disk.url).await.unwrap();
    let after = client(store.clone(), fake.clone()).await;
    assert!(after.shared_replay(&share.token).await.unwrap().is_some());
    // Accounts has forgotten its old events by now, so its numbers start low.
    accounts_says(&after, 0, snapshot(&fake, &[ann])).await;
    assert_eq!(after.shared_replay(&share.token).await.unwrap(), None);
    store.pool().close().await;

    let store = Store::connect(&disk.url).await.unwrap();
    let last = client(store.clone(), fake).await;
    assert_eq!(last.shared_replay(&share.token).await.unwrap(), None);
    store.pool().close().await;
}
