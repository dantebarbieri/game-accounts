use accounts_server::{
    AppState,
    auth::AuthState,
    config::{Config, GameConfig},
    http,
    matches::OpenMatch,
    queue::{Entry, Matchmaker, Partition},
};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;
use tower::ServiceExt;
use uuid::Uuid;

const CREDENTIAL: &str = "test-game-credential-256-bit-value";
const OTHER: &str = "other-game-credential-256-bit-value";

async fn setup(db: PgPool) -> AppState {
    for (id, credential) in [
        ("stratego", CREDENTIAL),
        ("sorry", OTHER),
        ("pandemic", "pandemic-test-credential-256-bit-value"),
    ] {
        sqlx::query(
            "INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$1,$2,$3)",
        )
        .bind(id)
        .bind(format!("https://{id}.example.test"))
        .bind(Sha256::digest(credential.as_bytes()).to_vec())
        .execute(&db)
        .await
        .unwrap();
    }
    let origin = "https://accounts.example.test".to_string();
    let games = vec![GameConfig {
        id: "stratego".into(),
        display_name: "Stratego".into(),
        origin: "https://stratego.example.test".into(),
        credential_file: "unused".into(),
    }];
    let map = games
        .iter()
        .map(|g| (g.origin.clone(), g.id.clone()))
        .collect::<HashMap<_, _>>();
    let auth = AuthState::from_env(db.clone(), origin.clone(), map).unwrap();
    AppState {
        db,
        auth,
        config: Arc::new(Config {
            public_origin: origin,
            public_bind: "127.0.0.1:8080".parse().unwrap(),
            internal_bind: "127.0.0.2:8081".parse().unwrap(),
            database_url: "unused".into(),
            games,
            vapid_key: None,
            vapid_subject: "https://accounts.example.test".into(),
            vapid_public_key: None,
        }),
        queue: Arc::new(Mutex::new(Matchmaker::default())),
    }
}
async fn account(state: &AppState) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,'full',$2)")
        .bind(id)
        .bind(format!("p{}", id.simple()))
        .execute(&state.db)
        .await
        .unwrap();
    id
}
async fn call(
    router: Router,
    method: &str,
    path: &str,
    body: Value,
    credential: &str,
) -> (StatusCode, Value) {
    let response = router
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("Authorization", format!("Bearer {credential}"))
                .header("Content-Type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"raw":String::from_utf8_lossy(&bytes)}));
    (status, value)
}
fn open_body(accounts: &[Uuid]) -> Value {
    json!({"pool":"stratego:1v1","rules_version":"1","source":"room","room_code":"TEST","seats":accounts.iter().enumerate().map(|(i,id)|json!({"seat":i,"account_id":id})).collect::<Vec<_>>()})
}

async fn bearer(state: &AppState, id: Uuid) -> String {
    use accounts_server::auth::{self, Account};
    let mut tx = state.db.begin().await.unwrap();
    let account: Account =
        sqlx::query_as("SELECT id,name::text,kind,flag FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let (sid, refresh, age) = auth::create_session(&mut tx, &account, "test", None)
        .await
        .unwrap();
    let response = auth::session_response(
        &state.auth,
        &mut tx,
        sid,
        account,
        "accounts",
        &refresh,
        age,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice::<Value>(&bytes).unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[sqlx::test(migrations = "./migrations")]
async fn game_drain_controls_are_scoped_and_stop_existing_queue_dispatch(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let internal = http::internal_routes().with_state(state.clone());
    let public = http::public_routes().with_state(state.clone());
    let ids = [account(&state).await, account(&state).await];
    let tokens = vec![bearer(&state, ids[0]).await, bearer(&state, ids[1]).await];
    let partition = Partition {
        game: "stratego".into(),
        pool: "stratego:1v1".into(),
        variant: "stratego".into(),
        rated: true,
        rules_version: "1".into(),
    };
    for token in &tokens {
        assert_eq!(
            call(
                public.clone(),
                "POST",
                "/v1/matchmaking/queue",
                json!(partition),
                token
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        call(
            public.clone(),
            "POST",
            "/internal/v1/accepting-new",
            json!({"accepting_new":false}),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            internal.clone(),
            "POST",
            "/internal/v1/accepting-new",
            json!({"accepting_new":false}),
            "wrong"
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            internal.clone(),
            "POST",
            "/internal/v1/accepting-new",
            json!({"accepting_new":false,"game":"sorry"}),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(
            internal.clone(),
            "POST",
            "/internal/v1/accepting-new",
            json!({"accepting_new":false}),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::OK
    );
    let other: bool = sqlx::query_scalar("SELECT accepting_new FROM games WHERE id='sorry'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert!(other);
    accounts_server::matchmaking::tick(&state).await.unwrap();
    assert!(state.queue.lock().await.requests.is_empty());
    assert_eq!(state.queue.lock().await.entries.len(), 2);
    assert_eq!(
        call(
            public.clone(),
            "POST",
            "/v1/matchmaking/queue",
            json!(partition),
            &tokens[0]
        )
        .await
        .1["error"],
        "game_draining"
    );
    accounts_server::admin::set_accepting_new(&state.db, "stratego", true)
        .await
        .unwrap();
    accounts_server::matchmaking::tick(&state).await.unwrap();
    let request = *state.queue.lock().await.requests.keys().next().unwrap();
    let path = format!("/v1/matchmaking/requests/{request}/accept");
    assert_eq!(
        call(public.clone(), "POST", &path, json!({}), &tokens[0])
            .await
            .0,
        StatusCode::OK
    );
    accounts_server::admin::set_accepting_new(&state.db, "stratego", false)
        .await
        .unwrap();
    assert_eq!(
        call(public.clone(), "POST", &path, json!({}), &tokens[1])
            .await
            .1["error"],
        "game_draining"
    );
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE kind='CreateRoom'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(events, 0);
    assert!(matches!(
        state.queue.lock().await.requests[&request].state,
        accounts_server::queue::RequestState::Reserved
    ));
    accounts_server::admin::set_accepting_new(&state.db, "stratego", true)
        .await
        .unwrap();
    assert_eq!(
        call(public, "POST", &path, json!({}), &tokens[1]).await.0,
        StatusCode::OK
    );
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE kind='CreateRoom' AND game_id='stratego'",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(events, 1);
    assert!(
        accounts_server::admin::set_accepting_new(&state.db, "unknown", false)
            .await
            .is_err()
    );
}
#[sqlx::test(migrations = "./migrations")]
async fn ingestion_is_late_safe_idempotent_and_credential_scoped(db: PgPool) {
    let state = setup(db).await;
    let router = http::internal_routes().with_state(state.clone());
    let ids = vec![account(&state).await, account(&state).await];
    let local = Uuid::new_v4();
    let path = format!("/internal/v1/matches/{local}");
    assert_eq!(
        call(router.clone(), "PUT", &path, open_body(&ids), CREDENTIAL)
            .await
            .0,
        StatusCode::OK
    );
    let payload = json!({"placements":[{"seat":0,"place":1},{"seat":1,"place":2}],"ended_at":"2000-01-01T00:00:00Z","duration_secs":0,"moves":0});
    let first = call(
        router.clone(),
        "POST",
        &format!("{path}/result"),
        json!({"payload":payload}),
        CREDENTIAL,
    )
    .await;
    assert_eq!(first.0, StatusCode::OK);
    assert_eq!(first.1["rated"], false);
    assert_eq!(
        call(
            router.clone(),
            "POST",
            &format!("{path}/result"),
            json!({"payload":payload}),
            CREDENTIAL
        )
        .await,
        first
    );
    let changed = json!({"payload":{ "placements":[{"seat":0,"place":2},{"seat":1,"place":1}],"ended_at":"2000-01-01T00:00:00Z","duration_secs":0,"moves":0}});
    assert_eq!(
        call(
            router.clone(),
            "POST",
            &format!("{path}/result"),
            changed,
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            router,
            "POST",
            &format!("{path}/result"),
            json!({"payload":payload}),
            OTHER
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
}
#[sqlx::test(migrations = "./migrations")]
async fn expired_open_cannot_touch_a_new_assigned_or_started_request(db: PgPool) {
    let state = setup(db).await;
    let ids = vec![account(&state).await, account(&state).await];
    let partition = Partition {
        game: "stratego".into(),
        variant: "stratego".into(),
        pool: "stratego:1v1".into(),
        rated: true,
        rules_version: "1".into(),
    };
    let now = Utc::now();
    let a;
    let b;
    {
        let mut q = state.queue.lock().await;
        for id in &ids {
            q.enqueue(
                Entry {
                    account: *id,
                    partition: partition.clone(),
                    rating: 1500.,
                    deviation: 350.,
                    joined: now,
                    connected: now,
                },
                now,
            )
            .unwrap();
        }
        a = q.propose(&ids, now).unwrap();
        for id in &ids {
            q.accept(a, *id, now).unwrap();
        }
        q.created(a, "stratego", "AAAA", now).unwrap();
        q.cancel(a, None, now);
        b = q.propose(&ids, now).unwrap();
        for id in &ids {
            q.accept(b, *id, now).unwrap();
        }
        q.created(b, "stratego", "BBBB", now).unwrap();
    }
    let router = http::internal_routes().with_state(state.clone());
    let mut body: OpenMatch = serde_json::from_value(open_body(&ids)).unwrap();
    body.source = "queue".into();
    body.request_id = Some(a);
    body.room_code = "AAAA".into();
    body.rated = true;
    body.variant = "stratego".into();
    let local_a = Uuid::new_v4();
    assert_eq!(
        call(
            router.clone(),
            "PUT",
            &format!("/internal/v1/matches/{local_a}"),
            serde_json::to_value(&body).unwrap(),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert!(matches!(
        state.queue.lock().await.requests[&b].state,
        accounts_server::queue::RequestState::Assigned { .. }
    ));
    body.request_id = Some(b);
    body.room_code = "BBBB".into();
    let local_b = Uuid::new_v4();
    assert_eq!(
        call(
            router.clone(),
            "PUT",
            &format!("/internal/v1/matches/{local_b}"),
            serde_json::to_value(&body).unwrap(),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::OK
    );
    body.request_id = Some(a);
    body.room_code = "AAAA".into();
    assert_eq!(
        call(
            router,
            "PUT",
            &format!("/internal/v1/matches/{local_a}"),
            serde_json::to_value(&body).unwrap(),
            CREDENTIAL
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM matches WHERE local_ref=$1")
        .bind(local_a)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(matches!(
        state.queue.lock().await.requests[&b].state,
        accounts_server::queue::RequestState::Started { .. }
    ));
}
#[sqlx::test(migrations = "./migrations")]
async fn lost_queued_open_response_is_voided_without_penalizing_players(db: PgPool) {
    let state = setup(db).await;
    let ids = vec![account(&state).await, account(&state).await];
    let now = Utc::now();
    let request_id;
    {
        let mut queue = state.queue.lock().await;
        let partition = Partition {
            game: "stratego".into(),
            variant: "stratego".into(),
            pool: "stratego:1v1".into(),
            rated: true,
            rules_version: "1".into(),
        };
        for id in &ids {
            queue
                .enqueue(
                    Entry {
                        account: *id,
                        partition: partition.clone(),
                        rating: 1500.,
                        deviation: 350.,
                        joined: now,
                        connected: now,
                    },
                    now,
                )
                .unwrap();
        }
        request_id = queue.propose(&ids, now).unwrap();
        for id in &ids {
            queue.accept(request_id, *id, now).unwrap();
        }
        queue.created(request_id, "stratego", "LOST", now).unwrap();
    }
    let router = http::internal_routes().with_state(state.clone());
    let mut body = open_body(&ids);
    body["source"] = json!("queue");
    body["variant"] = json!("stratego");
    body["request_id"] = json!(request_id);
    body["room_code"] = json!("LOST");
    body["rated"] = json!(true);
    let local = Uuid::new_v4();
    let path = format!("/internal/v1/matches/{local}");
    assert_eq!(
        call(router.clone(), "PUT", &path, body, CREDENTIAL).await.0,
        StatusCode::OK
    );
    // The game received no response and canceled without committing a move.
    for _ in 0..2 {
        assert_eq!(
            call(
                router.clone(),
                "POST",
                &format!("{path}/abandon"),
                json!({"reason":"no_contest"}),
                CREDENTIAL,
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    let status: String = sqlx::query_scalar("SELECT status FROM matches WHERE local_ref=$1")
        .bind(local)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(status, "void");
    let queue = state.queue.lock().await;
    assert!(queue.requests.is_empty());
    assert!(queue.cooldown.is_empty());
    let results: i64 = sqlx::query_scalar("SELECT count(*) FROM match_results")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(results, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn abandon_preserves_sorry_locked_places_and_forfeit_loss(db: PgPool) {
    let state = setup(db).await;
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(account(&state).await);
    }
    let router = http::internal_routes().with_state(state.clone());
    let local = Uuid::new_v4();
    let path = format!("/internal/v1/matches/{local}");
    let mut body = open_body(&ids);
    body["pool"] = json!("sorry:ffa4-playout");
    assert_eq!(
        call(router.clone(), "PUT", &path, body, OTHER).await.0,
        StatusCode::OK
    );
    for (seat, kind, place) in [
        (0, "finished", Some(1)),
        (1, "finished", Some(2)),
        (2, "disconnect", None),
    ] {
        assert_eq!(
            call(
                router.clone(),
                "POST",
                &format!("{path}/seat-outcomes"),
                json!({"seat":seat,"kind":kind,"place":place,"at":Utc::now()-Duration::seconds(2)}),
                OTHER
            )
            .await
            .0,
            StatusCode::OK
        );
    }
    assert_eq!(
        call(
            router,
            "POST",
            &format!("{path}/abandon"),
            json!({"reason":"unrecoverable"}),
            OTHER
        )
        .await
        .0,
        StatusCode::OK
    );
    let payload:Value=sqlx::query_scalar("SELECT r.payload FROM match_results r JOIN matches m ON m.id=r.match_id WHERE m.local_ref=$1").bind(local).fetch_one(&state.db).await.unwrap();
    assert_eq!(
        payload["placements"],
        json!([{"seat":0,"place":1},{"seat":1,"place":2},{"seat":2,"place":4},{"seat":3,"place":3}])
    );
}
