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
use std::sync::Arc;
use tokio::sync::Mutex;
use tower::ServiceExt;
use uuid::Uuid;

const CREDENTIAL: &str = "test-game-credential-256-bit-value";
const OTHER: &str = "other-game-credential-256-bit-value";
const FIVE_CROWNS: &str = "fivecrowns-test-credential-256-bit-value";
const FLIP7: &str = "flip7-test-credential-256-bit-value";
const RAGE: &str = "rage-test-credential-256-bit-value";

async fn setup(db: PgPool) -> AppState {
    for (id, credential) in [
        ("stratego", CREDENTIAL),
        ("sorry", OTHER),
        ("pandemic", "pandemic-test-credential-256-bit-value"),
        ("fivecrowns", FIVE_CROWNS),
        ("flip7", FLIP7),
        ("rage", RAGE),
    ] {
        sqlx::query(
            "INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$1,$2,$3)",
        )
        .bind(id)
        .bind(format!("https://games.example.test/{id}"))
        .bind(Sha256::digest(credential.as_bytes()).to_vec())
        .execute(&db)
        .await
        .unwrap();
    }
    let origin = "https://games.example.test".to_string();
    let games = vec![GameConfig {
        id: "stratego".into(),
        display_name: "Stratego".into(),
        url: "https://games.example.test/stratego".into(),
        credential_file: "unused".into(),
    }];
    let ids = games.iter().map(|g| g.id.clone()).collect();
    let auth = AuthState::from_env(db.clone(), origin.clone(), ids).unwrap();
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
            vapid_subject: "https://games.example.test".into(),
            vapid_public_key: None,
        }),
        queue: Arc::new(Mutex::new(Matchmaker::default())),
        shutdown: tokio::sync::watch::channel(false).1,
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
async fn shutdown_closes_both_event_streams_and_drains_server(db: PgPool) {
    let mut state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let id = account(&state).await;
    let token = bearer(&state, id).await;
    sqlx::query("INSERT INTO events(account_id,kind,payload) VALUES($1,'your_turn','{}')")
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    let (shutdown, mut receiver) = tokio::sync::watch::channel(false);
    state.shutdown = receiver.clone();
    let app = http::public_routes()
        .merge(http::internal_routes())
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = receiver.wait_for(|stopping| *stopping).await;
            })
            .await
            .unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut streams = Vec::new();
    for (path, credential) in [
        ("/v1/events", token.as_str()),
        ("/internal/v1/events", CREDENTIAL),
    ] {
        let mut response = client
            .get(format!("http://{address}{path}"))
            .bearer_auth(credential)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(2), response.chunk())
                .await
                .unwrap()
                .unwrap()
                .is_some()
        );
        streams.push(response);
    }
    // Both clients stay connected while the same signal stops accepts and bodies.
    shutdown.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        for mut response in streams {
            while response.chunk().await.unwrap().is_some() {}
        }
        server.await.unwrap();
    })
    .await
    .expect("SSE clients must not hold graceful shutdown open");

    // A handler racing with shutdown must also terminate without a new signal.
    let response = http::internal_routes()
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/internal/v1/events")
                .header("Authorization", format!("Bearer {CREDENTIAL}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        response.into_body().collect(),
    )
    .await
    .expect("already-signaled shutdown must end new streams")
    .unwrap();
}

#[sqlx::test(migrations = "./migrations")]
async fn profile_guest_rename_accepts_empty_flag_and_clear_without_rename_cooldown(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let id = account(&state).await;
    sqlx::query("UPDATE accounts SET kind='guest' WHERE id=$1")
        .bind(id)
        .execute(&state.db)
        .await
        .unwrap();
    let token = bearer(&state, id).await;
    let public = http::public_routes().with_state(state.clone());
    let (status, result) = call(
        public.clone(),
        "PATCH",
        "/v1/me",
        json!({"name":"Dante","flag":""}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    for flag in [json!("US"), Value::Null, json!("🌻"), json!("")] {
        let (status, result) = call(
            public.clone(),
            "PATCH",
            "/v1/me",
            json!({"name":"Dante","flag":flag}),
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let stored: Option<String> = sqlx::query_scalar("SELECT flag FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(
            stored,
            flag.as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        );
    }
    let (status, value) = call(
        public.clone(),
        "PATCH",
        "/v1/me",
        json!({"flag":"bad"}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value, json!({"error":"invalid_flag","field":"flag"}));
    let (status, value) = call(
        public.clone(),
        "PATCH",
        "/v1/me",
        json!({"name":"x"}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(value, json!({"error":"invalid_name","field":"name"}));
    let (status, value) = call(
        public,
        "PATCH",
        "/v1/me",
        json!({"name":"AnotherName"}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"], "rename_cooldown");
}

#[sqlx::test(migrations = "./migrations")]
async fn profile_name_collisions_distinguish_legacy_claim_from_taken_names(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let id = account(&state).await;
    let legacy = account(&state).await;
    sqlx::query("UPDATE accounts SET kind='legacy_unclaimed',name='Dante' WHERE id=$1")
        .bind(legacy)
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO skyjo_legacy_users(legacy_user_id,account_id,legacy_username) VALUES($1,$2,'Dante')")
        .bind(Uuid::new_v4()).bind(legacy).execute(&state.db).await.unwrap();
    let token = bearer(&state, id).await;
    let public = http::public_routes().with_state(state.clone());
    let (status, value) = call(
        public.clone(),
        "PATCH",
        "/v1/me",
        json!({"name":"dante","flag":""}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"], "name_reserved_skyjo");
    sqlx::query("UPDATE accounts SET kind='full' WHERE id=$1")
        .bind(legacy)
        .execute(&state.db)
        .await
        .unwrap();
    let (status, value) = call(public, "PATCH", "/v1/me", json!({"name":"Dante"}), &token).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"], "name_taken");
    sqlx::query("INSERT INTO held_names(name,account_id,until_at) VALUES('ReservedName',$1,now()+interval '1 day')")
        .bind(legacy).execute(&state.db).await.unwrap();
    let (status, value) = call(
        http::public_routes().with_state(state),
        "PATCH",
        "/v1/me",
        json!({"name":"reservedname"}),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(value["error"], "name_reserved");
}

#[sqlx::test(migrations = "./migrations")]
async fn public_config_only_lists_configured_oauth_providers_and_public_game_labels(db: PgPool) {
    let mut state = setup(db).await;
    let (status, config) = call(
        http::public_routes().with_state(state.clone()),
        "GET",
        "/v1/config",
        Value::Null,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(config["providers"], json!([]));
    state.auth.oauth.insert(
        "github".into(),
        accounts_server::oauth::ProviderConfig {
            client_id: "private-client".into(),
            client_secret: "private-secret".into(),
        },
    );
    let (_, config) = call(
        http::public_routes().with_state(state),
        "GET",
        "/v1/config",
        Value::Null,
        "",
    )
    .await;
    assert_eq!(config["providers"], json!(["github"]));
    assert_eq!(config["game_options"][0]["id"], "stratego");
    assert_eq!(config["game_options"][0]["name"], "Stratego");
    assert_eq!(
        config["game_options"][0]["url"],
        "https://games.example.test/stratego"
    );
    assert!(!config.to_string().contains("private-"));
}

async fn bot_account(state: &AppState, game: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,'bot',$2)")
        .bind(id)
        .bind(format!("b{}", id.simple()))
        .execute(&state.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO bot_profiles(account_id,game_id,strategy,strategy_version,description) VALUES($1,$2,$1::text,'1','test')")
        .bind(id).bind(game).execute(&state.db).await.unwrap();
    id
}

#[sqlx::test(migrations = "./migrations")]
async fn bot_seats_are_casual_in_every_pool_including_old_pandemic_opens(db: PgPool) {
    let state = setup(db).await;
    sqlx::query("INSERT INTO games(id,display_name,origin,credential_hash) VALUES('skyjo','Skyjo','https://games.example.test/skyjo',$1)")
        .bind(Sha256::digest(b"skyjo-test-credential-256-bit-value").to_vec())
        .execute(&state.db).await.unwrap();
    let router = http::internal_routes().with_state(state.clone());
    let human = account(&state).await;
    for (game, credential, pool, count) in [
        ("stratego", CREDENTIAL, "stratego:1v1", 2),
        ("stratego", CREDENTIAL, "fieldtactics:1v1", 2),
        ("stratego", CREDENTIAL, "stratego:casual", 2),
        ("stratego", CREDENTIAL, "fieldtactics:casual", 2),
        (
            "skyjo",
            "skyjo-test-credential-256-bit-value",
            "skyjo:ffa",
            3,
        ),
        (
            "skyjo",
            "skyjo-test-credential-256-bit-value",
            "skyjo:casual",
            3,
        ),
        ("fivecrowns", FIVE_CROWNS, "fivecrowns:ffa", 7),
        ("fivecrowns", FIVE_CROWNS, "fivecrowns:casual", 3),
        ("fivecrowns", FIVE_CROWNS, "fivecrowns:janet-ffa", 7),
        ("fivecrowns", FIVE_CROWNS, "fivecrowns:janet-casual", 3),
        ("flip7", FLIP7, "flip7:ffa", 8),
        ("flip7", FLIP7, "flip7:casual", 3),
        ("rage", RAGE, "rage:ffa", 8),
        ("rage", RAGE, "rage:casual", 3),
        ("sorry", OTHER, "sorry:ffa4-playout", 4),
        ("sorry", OTHER, "sorry:casual-playout", 4),
        (
            "pandemic",
            "pandemic-test-credential-256-bit-value",
            "pandemic:coop",
            3,
        ),
    ] {
        let bot = bot_account(&state, game).await;
        let local = Uuid::new_v4();
        let path = format!("/internal/v1/matches/{local}");
        let body = json!({"pool":pool,"rules_version":"1","source":"room","rated":true,"room_code":"BOTS",
            "seats":(0..count).map(|seat|json!({"seat":seat,"account_id":if seat==0{human}else{bot}})).collect::<Vec<_>>()});
        let (status, eligibility) =
            call(router.clone(), "PUT", &path, body.clone(), credential).await;
        assert_eq!(status, StatusCode::OK, "{pool}: {eligibility}");
        assert_eq!(eligibility["rated_at_open"], false, "{pool}");
        assert_eq!(eligibility["reasons"], json!(["bot_present"]), "{pool}");
        // A pre-upgrade open can have frozen rated eligibility. Both its retry
        // and eventual result must obey today's policy without an admin repair.
        sqlx::query("UPDATE matches SET open_eligibility='{\"eligible\":true,\"rated_at_open\":true,\"reasons\":[]}' WHERE local_ref=$1")
            .bind(local).execute(&state.db).await.unwrap();
        let (_, retry) = call(router.clone(), "PUT", &path, body, credential).await;
        assert_eq!(retry["rated_at_open"], false);
        assert_eq!(retry["reasons"], json!(["bot_present"]));
        let (status, result) = call(
            router.clone(), "POST", &format!("{path}/result"),
            json!({"placements":(0..count).map(|seat|json!({"seat":seat,"place":seat+1})).collect::<Vec<_>>(),
                "ended_at":Utc::now(),"duration_secs":120,"moves":10,
                "extra":{"difficulty":"standard","won":true}}), credential,
        ).await;
        assert_eq!(status, StatusCode::OK, "{pool}: {result}");
        assert_eq!(result["rated"], false);
        assert!(
            result["eligibility"]["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("bot_present"))
        );
    }
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM rating_events")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(events, 0);
    let (_, rejected) = call(router, "PUT", &format!("/internal/v1/matches/{}", Uuid::new_v4()),
        json!({"pool":"stratego:1v1","rules_version":"1","source":"rated_bots","rated":true,"room_code":"OLD","seats":[{"seat":0,"account_id":human},{"seat":1,"account_id":human}]}),
        CREDENTIAL).await;
    assert_eq!(rejected["error"], "invalid_match");
}

#[sqlx::test(migrations = "./migrations")]
async fn bots_keep_profile_comparisons_but_never_enter_human_leaderboards(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let human = account(&state).await;
    let bot = bot_account(&state, "stratego").await;
    for (id, fixed, rating) in [(human, false, 1500.0), (bot, true, 2200.0)] {
        sqlx::query("INSERT INTO ratings(account_id,pool,algo,r,rd,vol,games,last_rated_at,fixed) VALUES($1,'stratego:1v1','glicko2',$2,30,0.06,20,now(),$3)")
            .bind(id).bind(rating).bind(fixed).execute(&state.db).await.unwrap();
    }
    let token = bearer(&state, human).await;
    let public = http::public_routes().with_state(state.clone());
    let (status, leaderboard) = call(
        public.clone(),
        "GET",
        "/v1/leaderboards/stratego:1v1",
        json!(null),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(leaderboard.as_array().unwrap().len(), 1);
    assert_eq!(leaderboard[0]["id"], json!(human));
    assert_eq!(leaderboard[0]["rank"], 1);
    let (status, profile) = call(
        public.clone(),
        "GET",
        &format!("/v1/profiles/{bot}"),
        json!(null),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profile["ratings"][0]["rating"], 2200.0);
    assert_eq!(profile["ratings"][0]["fixed"], true);
    // Even malformed legacy non-fixed rows cannot expose a bot on the board.
    sqlx::query("UPDATE ratings SET fixed=false WHERE account_id=$1")
        .bind(bot)
        .execute(&state.db)
        .await
        .unwrap();
    let (_, leaderboard) = call(
        public,
        "GET",
        "/v1/leaderboards/stratego:1v1",
        json!(null),
        &token,
    )
    .await;
    assert_eq!(leaderboard.as_array().unwrap().len(), 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_bot_repair_replays_humans_preserves_anchors_and_is_atomic_and_repeatable(
    db: PgPool,
) {
    use accounts_server::{matches::ResultPayload, rating_store};
    use sqlx::ConnectOptions;
    let state = setup(db).await;
    let a = account(&state).await;
    let b = account(&state).await;
    let only_bot_games = account(&state).await;
    let bot = bot_account(&state, "stratego").await;
    let pandemic_bot = bot_account(&state, "pandemic").await;
    sqlx::query("INSERT INTO ratings(account_id,pool,algo,r,rd,vol,fixed) VALUES($1,'stratego:1v1','glicko2',1700,30,0.06,true),($2,'pandemic:coop','glicko2',1600,30,0.06,true)")
        .bind(bot).bind(pandemic_bot).execute(&state.db).await.unwrap();
    sqlx::query("INSERT INTO pandemic_opponents(pool,difficulty,players,r,rd) VALUES('pandemic:coop','standard',2,1700,30)")
        .execute(&state.db).await.unwrap();
    async fn record(
        state: &AppState,
        game: &str,
        pool: &str,
        seats: &[(Uuid, bool)],
        ended: i64,
    ) -> Uuid {
        let id = Uuid::new_v4();
        let result: ResultPayload = serde_json::from_value(json!({
            "placements":[{"seat":0,"place":1},{"seat":1,"place":2}],
            "ended_at":chrono::DateTime::from_timestamp(ended,0).unwrap(),
            "duration_secs":120,"moves":10,"extra":{"difficulty":"standard","won":true}
        }))
        .unwrap();
        let mut tx = state.db.begin().await.unwrap();
        // Seed the old policy's persisted events directly; new HTTP opens
        // cannot produce these bot-bearing rating events.
        sqlx::query("INSERT INTO matches(id,game_id,local_ref,pool,rules_version,source,time_control,open_payload,open_eligibility,room_code,status) VALUES($1,$2,$1,$3,'1','room','{}','{}','{\"eligible\":true}','PAST','finished')")
            .bind(id).bind(game).bind(pool).execute(&mut *tx).await.unwrap();
        for (seat, (account, bot)) in seats.iter().enumerate() {
            sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) VALUES($1,$2,$3,$4,$5)")
                .bind(id).bind(seat as i32).bind(account).bind(bot).bind(!bot).execute(&mut *tx).await.unwrap();
        }
        sqlx::query("INSERT INTO match_results(match_id,payload,payload_sha256,synthesized,rated,eligibility) VALUES($1,$2,$3,false,true,'{\"eligible\":true}')")
            .bind(id).bind(serde_json::to_value(&result).unwrap()).bind(vec![0u8]).execute(&mut *tx).await.unwrap();
        rating_store::apply(&mut tx, id, pool, &result, None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }
    let first = record(
        &state,
        "stratego",
        "stratego:1v1",
        &[(a, false), (bot, true)],
        1000,
    )
    .await;
    record(
        &state,
        "stratego",
        "stratego:1v1",
        &[(only_bot_games, false), (bot, true)],
        1100,
    )
    .await;
    let human_match = record(
        &state,
        "stratego",
        "stratego:1v1",
        &[(a, false), (b, false)],
        2000,
    )
    .await;
    let coop_bot = record(
        &state,
        "pandemic",
        "pandemic:coop",
        &[(a, false), (pandemic_bot, true)],
        1200,
    )
    .await;
    let coop_human = record(
        &state,
        "pandemic",
        "pandemic:coop",
        &[(a, false), (b, false)],
        2100,
    )
    .await;
    let fixed_before: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM ratings r WHERE fixed ORDER BY account_id")
            .fetch_all(&state.db)
            .await
            .unwrap();
    let opponent_before: Value = sqlx::query_scalar("SELECT to_jsonb(p) FROM pandemic_opponents p")
        .fetch_one(&state.db)
        .await
        .unwrap();
    let sequence: i64 = sqlx::query_scalar("SELECT seq FROM rating_events WHERE match_id=$1")
        .bind(human_match)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let url = state.db.connect_options().to_url_lossy().to_string();
    // A replay failure must roll back both voids and derived ratings.
    sqlx::query("UPDATE rating_events SET algo_version='unsupported' WHERE match_id=$1")
        .bind(human_match)
        .execute(&state.db)
        .await
        .unwrap();
    let failed = tokio::process::Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
        .env("DATABASE_URL", &url)
        .arg("void-bot-matches")
        .output()
        .await
        .unwrap();
    assert!(!failed.status.success());
    let status: String = sqlx::query_scalar("SELECT status FROM matches WHERE id=$1")
        .bind(first)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(status, "finished");
    let games: i32 =
        sqlx::query_scalar("SELECT games FROM ratings WHERE account_id=$1 AND pool='stratego:1v1'")
            .bind(a)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(games, 2);
    sqlx::query("UPDATE rating_events SET algo_version=$2 WHERE match_id=$1")
        .bind(human_match)
        .bind(game_ratings::ALGORITHM_VERSION)
        .execute(&state.db)
        .await
        .unwrap();
    for expected in [3, 0] {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
            .env("DATABASE_URL", &url)
            .arg("void-bot-matches")
            .output()
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(summary["bot_matches_voided"], expected);
    }
    let voided: i64 = sqlx::query_scalar("SELECT count(*) FROM matches m JOIN match_results r ON r.match_id=m.id WHERE m.status='void' AND m.void_reason='bot_present' AND NOT r.rated")
        .fetch_one(&state.db).await.unwrap();
    assert_eq!(voided, 3);
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM rating_events")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(events, 5);
    let vanished: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM ratings WHERE account_id=$1)")
            .bind(only_bot_games)
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert!(vanished);
    for id in [human_match, coop_human] {
        let players: Value =
            sqlx::query_scalar("SELECT players FROM rating_events WHERE match_id=$1")
                .bind(id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(players[0]["before"]["games"], 0);
        assert_eq!(players[0]["after"]["games"], 1);
        if id == human_match {
            let expected = game_ratings::update_glicko(
                Default::default(),
                Default::default(),
                game_ratings::Score::Win,
                2000,
                false,
                false,
            )
            .unwrap()
            .0;
            assert!((players[0]["after"]["r"].as_f64().unwrap() - expected.r).abs() < 1e-8);
        } else {
            assert_eq!(players[2]["opponent"]["difficulty"], "standard");
            assert_eq!(players[2]["before"], players[2]["after"]);
        }
    }
    let fixed_after: Vec<Value> =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM ratings r WHERE fixed ORDER BY account_id")
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert_eq!(fixed_before, fixed_after);
    let opponent_after: Value = sqlx::query_scalar("SELECT to_jsonb(p) FROM pandemic_opponents p")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(opponent_before, opponent_after);
    let after_sequence: i64 = sqlx::query_scalar("SELECT seq FROM rating_events WHERE match_id=$1")
        .bind(human_match)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(sequence, after_sequence);
    rating_store::recompute(&state.db, Some("pandemic:coop".into()), None, None)
        .await
        .unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM matches WHERE id=$1")
        .bind(coop_bot)
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(status, "void");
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

#[sqlx::test(migrations = "./migrations")]
async fn card_games_queue_and_rate_in_separate_pools(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let internal = http::internal_routes().with_state(state.clone());
    let mut ids = Vec::new();
    let mut tokens = Vec::new();
    for _ in 0..4 {
        let id = account(&state).await;
        tokens.push(bearer(&state, id).await);
        ids.push(id);
    }
    let pools = [
        ("fivecrowns", FIVE_CROWNS, "standard", "fivecrowns:ffa"),
        ("fivecrowns", FIVE_CROWNS, "janet", "fivecrowns:janet-ffa"),
        ("flip7", FLIP7, "standard", "flip7:ffa"),
        ("rage", RAGE, "standard", "rage:ffa"),
    ];
    for (index, (game, credential, variant, pool)) in pools.into_iter().enumerate() {
        for token in &tokens {
            let queued = call(
                public.clone(),
                "POST",
                "/v1/matchmaking/queue",
                json!({"game":game,"pool":pool,"variant":variant,"rated":true,"rules_version":"1"}),
                token,
            )
            .await;
            assert_eq!(queued.0, StatusCode::OK, "{pool}: {}", queued.1);
        }
        accounts_server::matchmaking::tick(&state).await.unwrap();
        let request = *state
            .queue
            .lock()
            .await
            .requests
            .iter()
            .find(|(_, r)| r.partition.pool == pool)
            .unwrap()
            .0;
        for token in &tokens {
            let path = format!("/v1/matchmaking/requests/{request}/accept");
            assert_eq!(
                call(public.clone(), "POST", &path, json!({}), token)
                    .await
                    .0,
                StatusCode::OK
            );
        }
        state
            .queue
            .lock()
            .await
            .created(request, game, "ROOM", Utc::now())
            .unwrap();
        let path = format!("/internal/v1/matches/{}", Uuid::new_v4());
        let mut body = open_body(&ids);
        body["pool"] = json!(pool);
        body["variant"] = json!(variant);
        body["source"] = json!("queue");
        body["rated"] = json!(true);
        body["request_id"] = json!(request);
        body["room_code"] = json!("ROOM");
        let opened = call(internal.clone(), "PUT", &path, body, credential).await;
        assert_eq!(opened.0, StatusCode::OK, "{pool}: {}", opened.1);
        assert_eq!(opened.1["rated_at_open"], true, "{pool}");
        // The first two seats share the win.
        let result = call(
            internal.clone(),
            "POST",
            &format!("{path}/result"),
            json!({"placements":Vec::from([1,1,3,4]).iter().enumerate().map(|(seat,place)|json!({"seat":seat,"place":place})).collect::<Vec<_>>(),
                "ended_at":Utc::now(),"duration_secs":900,"moves":200,"extra":{}}),
            credential,
        )
        .await;
        assert_eq!(result.0, StatusCode::OK, "{pool}: {}", result.1);
        assert_eq!(result.1["rated"], true, "{pool}: {}", result.1);
        let rated: Vec<String> =
            sqlx::query_scalar("SELECT pool FROM ratings WHERE account_id=$1 ORDER BY pool")
                .bind(ids[0])
                .fetch_all(&state.db)
                .await
                .unwrap();
        let mut expected: Vec<_> = pools[..=index].iter().map(|p| p.3).collect();
        expected.sort_unstable();
        assert_eq!(rated, expected);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn card_games_reject_foreign_pools_and_extra_seats(db: PgPool) {
    let state = setup(db).await;
    let router = http::internal_routes().with_state(state.clone());
    let mut ids = Vec::new();
    for _ in 0..8 {
        ids.push(account(&state).await);
    }
    for (credential, pool, seats, expected) in [
        (FIVE_CROWNS, "fivecrowns:janet-casual", 7, StatusCode::OK),
        (
            FIVE_CROWNS,
            "fivecrowns:casual",
            8,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (FLIP7, "flip7:casual", 8, StatusCode::OK),
        (
            FLIP7,
            "fivecrowns:casual",
            4,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            FIVE_CROWNS,
            "flip7:ffa",
            4,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            FLIP7,
            "flip7:janet-ffa",
            4,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (RAGE, "rage:casual", 8, StatusCode::OK),
        (RAGE, "flip7:ffa", 4, StatusCode::UNPROCESSABLE_ENTITY),
        (FLIP7, "rage:ffa", 4, StatusCode::UNPROCESSABLE_ENTITY),
    ] {
        let mut body = open_body(&ids[..seats]);
        body["pool"] = json!(pool);
        let path = format!("/internal/v1/matches/{}", Uuid::new_v4());
        let (status, value) = call(router.clone(), "PUT", &path, body, credential).await;
        assert_eq!(status, expected, "{pool} with {seats} seats: {value}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn parties_invite_only_friends_and_can_be_dismissed(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let (host, friend, stranger) = (
        account(&state).await,
        account(&state).await,
        account(&state).await,
    );
    let (host_token, friend_token) = (bearer(&state, host).await, bearer(&state, friend).await);
    let (a, b) = if host < friend {
        (host, friend)
    } else {
        (friend, host)
    };
    sqlx::query("INSERT INTO friendships(a,b,status,requested_by) VALUES($1,$2,'accepted',$1)")
        .bind(a)
        .bind(b)
        .execute(&state.db)
        .await
        .unwrap();

    let (status, link) = call(
        public.clone(),
        "POST",
        "/v1/parties",
        json!({"game":"sorry"}),
        &host_token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    let url = link["url"].as_str().unwrap();
    assert!(url.starts_with("https://games.example.test/sorry/party/"));

    // One stranger in the list sends nothing to anyone.
    let (status, _) = call(
        public.clone(),
        "POST",
        "/v1/parties",
        json!({"game":"sorry","to":[friend,stranger]}),
        &host_token,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, invites) = call(
        public.clone(),
        "GET",
        "/v1/me/invites",
        json!({}),
        &friend_token,
    )
    .await;
    assert_eq!(invites, json!([]));

    // A second invite to the same game replaces the first.
    let mut latest = Value::Null;
    for _ in 0..2 {
        let (status, value) = call(
            public.clone(),
            "POST",
            "/v1/parties",
            json!({"game":"sorry","to":[friend]}),
            &host_token,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        latest = value;
    }
    let (_, invites) = call(
        public.clone(),
        "GET",
        "/v1/me/invites",
        json!({}),
        &friend_token,
    )
    .await;
    assert_eq!(invites.as_array().unwrap().len(), 1);
    assert_eq!(invites[0]["url"], latest["url"]);
    assert_eq!(invites[0]["from"]["id"], json!(host));

    let path = format!("/v1/invites/{}", invites[0]["id"].as_str().unwrap());
    let outsider = bearer(&state, stranger).await;
    call(public.clone(), "DELETE", &path, json!({}), &outsider).await;
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM invites")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(left, 1);
    call(public.clone(), "DELETE", &path, json!({}), &friend_token).await;
    let (_, invites) = call(public, "GET", "/v1/me/invites", json!({}), &friend_token).await;
    assert_eq!(invites, json!([]));
}

#[sqlx::test(migrations = "./migrations")]
async fn polling_the_queue_state_keeps_a_player_waiting(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let player = account(&state).await;
    let old = Utc::now() - Duration::seconds(14);
    state.queue.lock().await.entries.insert(
        player,
        Entry {
            account: player,
            partition: Partition {
                game: "stratego".into(),
                variant: "stratego".into(),
                pool: "stratego:casual".into(),
                rated: false,
                rules_version: "2".into(),
            },
            rating: 1500.,
            deviation: 350.,
            joined: old,
            connected: old,
        },
    );
    let token = bearer(&state, player).await;
    let (_, value) = call(public, "GET", "/v1/matchmaking/state", json!({}), &token).await;
    assert_eq!(value["state"], "queued");
    let mut queue = state.queue.lock().await;
    queue.expire(Utc::now() + Duration::seconds(5));
    assert!(queue.entries.contains_key(&player));
}

#[sqlx::test(migrations = "./migrations")]
async fn portal_matches_meet_at_a_party_link(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let id = account(&state).await;
        let token = bearer(&state, id).await;
        let (status, value) = call(
            public.clone(),
            "POST",
            "/v1/matchmaking/casual",
            json!({"game":"stratego"}),
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        tokens.push(token);
    }
    accounts_server::matchmaking::tick(&state).await.unwrap();
    let mut urls = Vec::new();
    for token in &tokens {
        let (_, value) = call(
            public.clone(),
            "GET",
            "/v1/matchmaking/state",
            json!({}),
            token,
        )
        .await;
        assert_eq!(value["state"], "reserved");
        let path = format!(
            "/v1/matchmaking/requests/{}/accept",
            value["request_id"].as_str().unwrap()
        );
        let (status, _) = call(public.clone(), "POST", &path, json!({}), token).await;
        assert_eq!(status, StatusCode::OK);
    }
    for token in &tokens {
        let (_, value) = call(
            public.clone(),
            "GET",
            "/v1/matchmaking/state",
            json!({}),
            token,
        )
        .await;
        assert_eq!(value["state"], "assigned");
        urls.push(value["url"].as_str().unwrap().to_owned());
    }
    assert_eq!(urls[0], urls[1]);
    assert!(urls[0].contains("/party/"), "{}", urls[0]);
    // The game has no room to make for them.
    let events: i64 = sqlx::query_scalar("SELECT count(*) FROM events WHERE kind='CreateRoom'")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(events, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn invite_alerts_and_turn_reminders_are_separate_choices(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let id = account(&state).await;
    let token = bearer(&state, id).await;
    for (choice, games, invites) in [
        (json!({"games":["stratego"]}), vec!["stratego"], false),
        (json!({"invites":true}), vec!["stratego"], true),
        (json!({"games":[]}), vec![], true),
        (json!({"invites":false}), vec![], false),
    ] {
        let mut body = json!({"endpoint":"https://web.push.apple.com/a","p256dh":"p","auth":"a"});
        body.as_object_mut()
            .unwrap()
            .extend(choice.as_object().unwrap().clone());
        let (status, value) = call(
            public.clone(),
            "POST",
            "/v1/push/subscriptions",
            body,
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let stored: (Vec<String>, bool) =
            sqlx::query_as("SELECT games,invites FROM push_subscriptions WHERE account_id=$1")
                .bind(id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(
            stored,
            (games.iter().map(|g| g.to_string()).collect(), invites)
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn turn_alerts_carry_the_room_to_open(db: PgPool) {
    let state = setup(db).await;
    let players = [account(&state).await, account(&state).await];
    let local = Uuid::new_v4();
    let (status, value) = call(
        http::internal_routes().with_state(state.clone()),
        "PUT",
        &format!("/internal/v1/matches/{local}"),
        open_body(&players),
        CREDENTIAL,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let id: Uuid = sqlx::query_scalar("SELECT id FROM matches WHERE local_ref=$1")
        .bind(local)
        .fetch_one(&state.db)
        .await
        .unwrap();
    let payload = accounts_server::push_delivery::turn_payload(&state.db, "stratego", id, local)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(payload).unwrap(),
        json!({"game":"stratego","match":local,"kind":"your_turn","room":"TEST"})
    );
}

/// Runs the real admin command against this test's database.
fn admin(db: &PgPool, args: &[&str]) -> std::process::Output {
    let mut url = url::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
    url.set_path(db.connect_options().get_database().unwrap());
    std::process::Command::new(env!("CARGO_BIN_EXE_accounts-admin"))
        .args(args)
        .env("DATABASE_URL", url.as_str())
        .env("ACCOUNTS_ENGINE_BUILD_RAGE", "rage-server/0.1.0")
        .env("ACCOUNTS_RULES_VERSION_RAGE", "1")
        .output()
        .unwrap()
}

/// Queues four new players for a rated game of Rage and has them accept it.
async fn matched_for_rage(state: &AppState) -> (Uuid, Vec<Uuid>) {
    let public = http::public_routes().with_state(state.clone());
    let mut players = Vec::new();
    let mut tokens = Vec::new();
    for _ in 0..4 {
        let id = account(state).await;
        let token = bearer(state, id).await;
        let (status, value) = call(
            public.clone(),
            "POST",
            "/v1/matchmaking/queue",
            json!({"game":"rage","pool":"rage:ffa","variant":"standard","rated":true,"rules_version":"1"}),
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        players.push(id);
        tokens.push(token);
    }
    accounts_server::matchmaking::tick(state).await.unwrap();
    for token in &tokens {
        let (_, value) = call(
            public.clone(),
            "GET",
            "/v1/matchmaking/state",
            json!({}),
            token,
        )
        .await;
        let path = format!(
            "/v1/matchmaking/requests/{}/accept",
            value["request_id"].as_str().unwrap()
        );
        let (status, _) = call(public.clone(), "POST", &path, json!({}), token).await;
        assert_eq!(status, StatusCode::OK);
    }
    let event: Value = sqlx::query_scalar(
        "SELECT payload FROM events WHERE game_id='rage' AND kind='CreateRoom' ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(&state.db)
    .await
    .unwrap();
    // rage-server refuses anything else.
    for (key, value) in [
        ("pool", json!("rage:ffa")),
        ("variant", json!("standard")),
        ("rules_version", json!("1")),
        ("rated", json!(true)),
        ("start", json!("on_join")),
        ("time_control", json!({"realtime":{"turn_secs":60}})),
    ] {
        assert_eq!(event[key], value, "{key}");
    }
    let seats = event["seats"].as_array().unwrap();
    let players = (0..players.len())
        .map(|i| {
            assert_eq!(seats[i]["seat"], json!(i));
            seats[i]["account_id"].as_str().unwrap().parse().unwrap()
        })
        .collect();
    (
        event["request_id"].as_str().unwrap().parse().unwrap(),
        players,
    )
}

#[sqlx::test(migrations = "./migrations")]
async fn everything_the_rage_server_sends_is_accepted(db: PgPool) {
    let mut state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let mut config = (*state.config).clone();
    config.games.push(GameConfig {
        id: "rage".into(),
        display_name: "Rage".into(),
        url: "https://games.example.test/rage".into(),
        credential_file: "unused".into(),
    });
    state.config = Arc::new(config);
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rage");
    for args in [
        ["bots", "sync", "--manifest", "bots.json"].as_slice(),
        ["calibration", "import", "calibration.json"].as_slice(),
    ] {
        let file = format!("{fixtures}/{}", args.last().unwrap());
        let args = [&args[..args.len() - 1], &[file.as_str()]].concat();
        let output = admin(&state.db, &args);
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let internal = http::internal_routes().with_state(state.clone());
    let (_, bots) = call(
        internal.clone(),
        "GET",
        "/internal/v1/bots",
        Value::Null,
        RAGE,
    )
    .await;
    let bots = bots.as_array().unwrap();
    assert_eq!(bots.len(), 9);
    // Fibber and Skeptic play only with Challenges and have no rating.
    let rated: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ratings WHERE pool='rage:ffa' AND fixed")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!(rated, 7);

    let games: Value = serde_json::from_str(
        &std::fs::read_to_string(format!("{fixtures}/requests.json")).unwrap(),
    )
    .unwrap();
    for (name, requests) in games.as_object().unwrap() {
        let queued = ["matched", "rated", "forfeit"].contains(&name.as_str());
        let (request, players) = if queued {
            matched_for_rage(&state).await
        } else {
            (Uuid::new_v4(), vec![account(&state).await])
        };
        let mut text = requests
            .to_string()
            .replace("{request}", &request.to_string())
            .replace("{match}", &Uuid::new_v4().to_string())
            .replace("{now}", &Utc::now().to_rfc3339())
            .replace(
                "{started}",
                &(Utc::now() - Duration::minutes(15)).to_rfc3339(),
            );
        for (i, id) in players.iter().enumerate() {
            text = text.replace(&format!("{{player{i}}}"), &id.to_string());
        }
        for bot in bots {
            text = text.replace(
                &format!("{{{}}}", bot["strategy"].as_str().unwrap()),
                bot["account_id"].as_str().unwrap(),
            );
        }
        let requests: Vec<Value> = serde_json::from_str(&text).unwrap();
        if queued && name != "matched" {
            state
                .queue
                .lock()
                .await
                .created(
                    request,
                    "rage",
                    requests[0]["body"]["room_code"].as_str().unwrap(),
                    Utc::now(),
                )
                .unwrap();
        }
        for r in requests {
            let path = r["path"].as_str().unwrap();
            let method = r["method"].as_str().unwrap();
            let (status, value) =
                call(internal.clone(), method, path, r["body"].clone(), RAGE).await;
            assert_eq!(status, StatusCode::OK, "{name} {path}: {value}");
            if method == "PUT" && path.contains("/matches/") {
                assert_eq!(value["rated_at_open"], queued, "{name}: {value}");
            } else if path.contains("/history/") {
                assert_eq!(value["status"], "stored", "{name}");
            } else if path.ends_with("/result") {
                assert_eq!(value["rated"], queued, "{name}: {value}");
            }
        }
        if name == "rated" {
            // Seat 0 lost with a negative total; seats 1 and 3 share the win.
            let public = http::public_routes().with_state(state.clone());
            for (seat, result, score) in [(0, "loss", -29.0), (1, "draw", -4.0), (3, "draw", -4.0)]
            {
                let token = bearer(&state, players[seat]).await;
                let (_, page) = call(
                    public.clone(),
                    "GET",
                    "/v1/me/history?score_max=-1",
                    Value::Null,
                    &token,
                )
                .await;
                let game = &page["items"][0];
                assert_eq!(game["result"], result, "{page}");
                assert_eq!(game["score"], score);
                assert_eq!(game["score_order"], "desc");
            }
            let ratings: Vec<f64> = sqlx::query_scalar(
                "SELECT r.r FROM ratings r JOIN unnest($1::uuid[]) WITH ORDINALITY p(id,n) ON p.id=r.account_id WHERE pool='rage:ffa' ORDER BY n",
            )
            .bind(&players)
            .fetch_all(&state.db)
            .await
            .unwrap();
            assert!(ratings[0] < ratings[2] && ratings[2] < ratings[1]);
            assert_eq!(ratings[1], ratings[3]);
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn rage_groups_shrink_while_waiting_and_meet_at_a_party_link(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let public = http::public_routes().with_state(state.clone());
    let host = bearer(&state, account(&state).await).await;
    let (status, link) = call(
        public.clone(),
        "POST",
        "/v1/parties",
        json!({"game":"rage"}),
        &host,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{link}");
    let id = link["url"]
        .as_str()
        .unwrap()
        .strip_prefix("https://games.example.test/rage/party/")
        .unwrap();
    assert!(Uuid::parse_str(id).is_ok());
    let (status, value) = call(
        public,
        "POST",
        "/v1/matchmaking/casual",
        json!({"game":"rage"}),
        &host,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");

    for (players, waited, matched) in [
        (4, 0, true),
        (3, 25, false),
        (3, 31, true),
        (2, 55, false),
        (2, 61, true),
    ] {
        let mut queue = Matchmaker::default();
        let joined = Utc::now() - Duration::seconds(waited);
        for _ in 0..players {
            let player = account(&state).await;
            queue.entries.insert(
                player,
                Entry {
                    account: player,
                    partition: Partition {
                        game: "rage".into(),
                        variant: "standard".into(),
                        pool: "rage:ffa".into(),
                        rated: true,
                        rules_version: "1".into(),
                    },
                    rating: 1500.,
                    deviation: 350.,
                    joined,
                    connected: Utc::now(),
                },
            );
        }
        *state.queue.lock().await = queue;
        accounts_server::matchmaking::tick(&state).await.unwrap();
        assert_eq!(
            state.queue.lock().await.requests.len(),
            usize::from(matched),
            "{players} players after {waited} seconds"
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_game_that_is_not_set_up_is_politely_refused(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    sqlx::query("DELETE FROM games WHERE id='rage'")
        .execute(&state.db)
        .await
        .unwrap();
    let public = http::public_routes().with_state(state.clone());
    let token = bearer(&state, account(&state).await).await;
    let (_, config) = call(public.clone(), "GET", "/v1/config", Value::Null, "").await;
    assert!(!config.to_string().contains("rage"));
    for (path, body) in [
        ("/v1/parties", json!({"game":"rage"})),
        ("/v1/matchmaking/casual", json!({"game":"rage"})),
        (
            "/v1/matchmaking/queue",
            json!({"game":"rage","pool":"rage:casual","variant":"standard","rated":false,"rules_version":"1"}),
        ),
    ] {
        let (status, value) = call(public.clone(), "POST", path, body, &token).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {value}");
        assert_eq!(value["error"], "game_draining");
    }
}

async fn send(
    app: &Router,
    request: axum::http::request::Builder,
    body: &str,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap();
    let (status, headers) = (response.status(), response.headers().clone());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[sqlx::test(migrations = "./migrations")]
async fn everything_but_the_portal_is_served_under_accounts(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let app = http::public_app(state);
    for (path, kind) in [
        ("/", "text/html"),
        ("/sw.js", "text/javascript"),
        ("/manifest.webmanifest", "application/manifest+json"),
        ("/accounts/login", "text/html"),
        ("/accounts/settings", "text/html"),
        ("/accounts/history", "text/html"),
        ("/accounts/recover", "text/html"),
        ("/accounts/claim/skyjo", "text/html"),
        ("/accounts/admin", "text/html"),
        (
            "/accounts/profiles/00000000-0000-4000-8000-000000000003",
            "text/html",
        ),
        ("/accounts/v1/config", "application/json"),
        ("/accounts/v1/ready", "application/json"),
        ("/accounts/.well-known/jwks.json", "application/json"),
    ] {
        // Another site asking gets no permission to read the answer.
        let request = Request::builder()
            .uri(path)
            .header("Origin", "https://evil.example");
        let (status, headers, _) = send(&app, request, "").await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(
            headers["content-type"].to_str().unwrap().starts_with(kind),
            "{path}"
        );
        assert!(headers.contains_key("cache-control"), "{path}");
        assert!(
            !headers.contains_key("access-control-allow-origin"),
            "{path}"
        );
        if kind == "text/html" {
            assert_eq!(headers["content-security-policy"], "frame-ancestors 'none'");
        }
    }
    for path in ["/accounts", "/accounts/"] {
        let (status, headers, _) = send(&app, Request::builder().uri(path), "").await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(headers["location"], "/accounts/settings");
    }
    for path in [
        "/v1/config",
        "/login",
        "/settings",
        "/frame",
        "/popup",
        "/accounts/frame",
        "/accounts/popup",
        "/static/accounts.js",
        "/skyjo/",
        "/internal/v1/health",
        "/accounts/internal/v1/health",
    ] {
        let (status, ..) = send(&app, Request::builder().uri(path), "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn signed_out_visitors_get_party_links_and_public_profiles_only(db: PgPool) {
    let state = setup(db).await;
    state.auth.initialize_keys().await.unwrap();
    let app = http::public_app(state.clone());
    let player = account(&state).await;
    let post = |path: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/accounts{path}"))
            .header("Content-Type", "application/json")
    };
    let (status, _, body) = send(&app, post("/v1/parties"), r#"{"game":"stratego"}"#).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = serde_json::from_str::<Value>(&body).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        url.starts_with("https://games.example.test/stratego/party/"),
        "{url}"
    );
    let invite = json!({"game":"stratego","to":[player]}).to_string();
    let (status, ..) = send(&app, post("/v1/parties"), &invite).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A broken token is an error, never a silent fall back to signed out.
    let request = post("/v1/parties").header("Authorization", "Bearer broken");
    let (status, ..) = send(&app, request, r#"{"game":"stratego"}"#).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, ..) = send(
        &app,
        post("/v1/matchmaking/casual"),
        r#"{"game":"stratego"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let get = |path: String| Request::builder().uri(format!("/accounts{path}"));
    let (status, _, body) = send(&app, get(format!("/v1/profiles/{player}")), "").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["recent_games"],
        json!([])
    );
    for path in [
        "/v1/me",
        "/v1/me/games",
        "/v1/me/history",
        "/v1/friends",
        "/v1/me/invites",
    ] {
        let (status, ..) = send(&app, get(path.into()), "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM accounts")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(accounts, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn admin_changes_need_the_owner_and_a_recent_passkey(db: PgPool) {
    use accounts_server::auth::{self, Account, REFRESH_COOKIE};
    let state = setup(db).await;
    let app = http::public_app(state.clone());
    let owner = account(&state).await;
    let mut tx = state.db.begin().await.unwrap();
    let details: Account =
        sqlx::query_as("SELECT id,name::text,kind,flag FROM accounts WHERE id=$1")
            .bind(owner)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let (sid, token, _) = auth::create_session(&mut tx, &details, "test", Some("passkey"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let stale = async |origin: &str| {
        let request = Request::builder()
            .method("POST")
            .uri("/accounts/admin/stale")
            .header("Origin", origin)
            .header("Content-Type", "application/json")
            .header("Cookie", format!("{REFRESH_COOKIE}={token}"));
        send(&app, request, "{}").await.0
    };
    let own = "https://games.example.test";
    assert_eq!(stale(own).await, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE accounts SET is_owner=true WHERE id=$1")
        .bind(owner)
        .execute(&state.db)
        .await
        .unwrap();
    assert_eq!(stale(own).await, StatusCode::OK);
    assert_eq!(stale("https://evil.example").await, StatusCode::FORBIDDEN);

    // Suspending someone signs their browser out; it does not hand it a guest.
    let player = account(&state).await;
    let mut tx = state.db.begin().await.unwrap();
    let details: Account =
        sqlx::query_as("SELECT id,name::text,kind,flag FROM accounts WHERE id=$1")
            .bind(player)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let (_, players, _) = auth::create_session(&mut tx, &details, "test", None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let post = |path: &str, token: &str| {
        Request::builder()
            .method("POST")
            .uri(format!("/accounts{path}"))
            .header("Origin", own)
            .header("Content-Type", "application/json")
            .header("Cookie", format!("{REFRESH_COOKIE}={token}"))
    };
    let suspend = json!({"action":"suspend","reason":"test"}).to_string();
    let request = post(&format!("/admin/accounts/{player}"), &token);
    let (status, _, body) = send(&app, request, &suspend).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let request = post("/v1/session/ensure", &players);
    let (status, _, body) = send(&app, request, r#"{"scope":"game","game":"stratego"}"#).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"account":null}"#)
    );
    for change in [
        "reauth_at=now()-interval '6 minutes'",
        "reauth_at=now(),reauth_method='github'",
        "reauth_at=NULL,reauth_method=NULL",
    ] {
        sqlx::query(&format!("UPDATE sessions SET {change} WHERE id=$1"))
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(stale(own).await, StatusCode::FORBIDDEN, "{change}");
    }
}

/// Games stop a deleted player's replay links on the strength of this list, so it must
/// name the account to a game that connects long after the deletion.
#[sqlx::test(migrations = "./migrations")]
async fn games_learn_of_a_deleted_account_however_late_they_connect(db: PgPool) {
    let mut state = setup(db).await;
    // The stream ends once the other half is gone.
    let (_running, shutdown) = tokio::sync::watch::channel(false);
    state.shutdown = shutdown;
    state.auth.initialize_keys().await.unwrap();
    let (gone, stays) = (account(&state).await, account(&state).await);
    let token = bearer(&state, gone).await;
    sqlx::query("UPDATE sessions SET reauth_at=now() WHERE account_id=$1")
        .bind(gone)
        .execute(&state.db)
        .await
        .unwrap();
    let app = http::public_routes()
        .merge(http::internal_routes())
        .with_state(state.clone());
    let (status, body) = call(app.clone(), "DELETE", "/v1/me", json!({}), &token).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    accounts_server::admin::maintenance(&state).await.unwrap();

    let response = app
        .oneshot(
            Request::builder()
                .uri("/internal/v1/events")
                .header("Authorization", format!("Bearer {CREDENTIAL}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut body = response.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    let first = String::from_utf8(first.to_vec()).unwrap();
    assert!(first.contains("Snapshot"), "{first}");
    let data = first.lines().find_map(|l| l.strip_prefix("data:")).unwrap();
    let snapshot: Value = serde_json::from_str(data.trim()).unwrap();
    assert_eq!(snapshot["suspended_accounts"], json!([gone]));
    assert!(!first.contains(&stays.to_string()));
}
