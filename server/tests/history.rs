use accounts_server::{
    AppState,
    auth::AuthState,
    config::{Config, GameConfig},
    http,
    queue::Matchmaker,
};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use tokio::sync::Mutex;
use tower::ServiceExt;
use uuid::Uuid;

const STRATEGO: &str = "test-game-credential-256-bit-value";
const SORRY: &str = "other-game-credential-256-bit-value";
const PANDEMIC: &str = "pandemic-test-credential-256-bit-value";

async fn setup(db: PgPool) -> AppState {
    for (id, credential) in [
        ("stratego", STRATEGO),
        ("sorry", SORRY),
        ("pandemic", PANDEMIC),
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
    auth.initialize_keys().await.unwrap();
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
async fn account(state: &AppState, kind: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,$2,$3)")
        .bind(id)
        .bind(kind)
        .bind(format!("p{}", &id.simple().to_string()[..12]))
        .execute(&state.db)
        .await
        .unwrap();
    id
}
async fn bot(state: &AppState, game: &str, strategy: &str) -> Uuid {
    let id = account(state, "bot").await;
    sqlx::query("INSERT INTO bot_profiles(account_id,game_id,strategy,strategy_version,description) VALUES($1,$2,$3,'1','test')")
        .bind(id).bind(game).bind(strategy).execute(&state.db).await.unwrap();
    id
}
fn router(state: &AppState) -> Router {
    http::public_routes()
        .merge(http::internal_routes())
        .with_state(state.clone())
}
async fn call(
    state: &AppState,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: &str,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("Authorization", format!("Bearer {token}"));
    let body = match body {
        Some(body) => {
            request = request.header("Content-Type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let response = router(state)
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| json!({"raw":String::from_utf8_lossy(&bytes)})),
    )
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

fn seat(seat: i32, account: Option<Uuid>, kind: &str, result: &str) -> Value {
    json!({"seat":seat,"account_id":account,"kind":kind,"display_name":format!("Seat {seat}"),"result":result,"end":"completed"})
}
fn report(seats: Vec<Value>, ended_at: &str) -> Value {
    json!({"schema":1,"started_at":"2026-01-01T00:00:00Z","ended_at":ended_at,"duration_secs":600,"moves":40,
        "end":"completed","rated":false,"pool":"stratego:casual","variant":"stratego","rules_version":"2",
        "engine_build":"test","seats":seats,"metadata":{"end_reason":"flag_captured"},"facets":{"variant":"stratego"},
        "replay":{"available":true,"format":1,"bytes":10}})
}
async fn put(state: &AppState, credential: &str, local: Uuid, body: Value) -> (StatusCode, Value) {
    call(
        state,
        "PUT",
        &format!("/internal/v1/history/{local}"),
        Some(body),
        credential,
    )
    .await
}
async fn list(state: &AppState, token: &str, query: &str) -> Value {
    let (status, body) = call(
        state,
        "GET",
        &format!("/v1/me/history?{query}"),
        None,
        token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[sqlx::test(migrations = "./migrations")]
async fn private_reviews_are_seat_scoped_and_do_not_rate_games(db: PgPool) {
    let state = setup(db).await;
    let a = account(&state, "full").await;
    let b = account(&state, "full").await;
    let alice = bearer(&state, a).await;
    let bob = bearer(&state, b).await;
    let mut review =
        json!({"seat":0,"version":"v1","decisions":16,"lower":1200,"rating":1400,"upper":1600});
    // Reviewing an older match last must not move it ahead of a newer one.
    for i in [2, 0, 1] {
        let local = Uuid::new_v4();
        let body = report(
            vec![
                seat(0, Some(a), "full", "win"),
                seat(1, Some(b), "full", "loss"),
            ],
            &format!("2026-01-01T00:1{i}:00Z"),
        );
        assert_eq!(
            put(&state, STRATEGO, local, body).await.1["status"],
            "stored"
        );
        let path = format!("/v1/me/reviews/stratego/{local}");
        review["version"] = json!(if i == 0 { "v0" } else { "v1" });
        review["rating"] = json!(1400 + i);
        let mut bad = review.clone();
        bad["upper"] = json!(1100);
        assert_eq!(
            call(&state, "PUT", &path, Some(bad), &alice).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert_eq!(
            call(&state, "PUT", &path, Some(review.clone()), &bob)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        for _ in 0..2 {
            assert_eq!(
                call(&state, "PUT", &path, Some(review.clone()), &alice)
                    .await
                    .0,
                StatusCode::OK
            );
        }
    }
    let items = list(&state, &alice, "").await;
    assert_eq!(items["items"][0]["review"]["rating"], 1402);
    assert_eq!(items["items"][0]["rated"], false);
    assert!(list(&state, &bob, "").await["items"][0]["review"].is_null());
    let filters = "/v1/me/history/filters";
    let trends = &call(&state, "GET", filters, None, &alice).await.1["trends"];
    assert_eq!(trends.as_array().unwrap().len(), 1);
    let trend = &trends[0];
    assert_eq!(trend["game"], "stratego");
    assert_eq!(trend["version"], "v1");
    assert_eq!(trend["ratings"], json!([1402, 1401]));
    let points = trend["points"].as_array().unwrap();
    assert_eq!(points.len(), 2);
    for (i, point) in points.iter().enumerate() {
        let item = &items["items"][i];
        for key in ["id", "ended_at", "result", "replay_url"] {
            assert_eq!(point[key], item[key]);
        }
        assert_eq!(point["rating"], item["review"]["rating"]);
        assert_eq!(point["opponents"], json!([item["players"][1]["name"]]));
    }
    assert_eq!(
        call(&state, "GET", filters, None, &bob).await.1["trends"],
        json!([])
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn reports_are_idempotent_conflict_safe_and_credential_scoped(db: PgPool) {
    let state = setup(db).await;
    let a = account(&state, "full").await;
    let b = account(&state, "full").await;
    let local = Uuid::new_v4();
    let body = report(
        vec![
            seat(0, Some(a), "full", "win"),
            seat(1, Some(b), "full", "loss"),
        ],
        "2026-01-01T00:10:00Z",
    );
    assert_eq!(
        put(&state, STRATEGO, local, body.clone()).await.1["status"],
        "stored"
    );
    // A retry after a lost response must not duplicate anything.
    assert_eq!(
        put(&state, STRATEGO, local, body.clone()).await.1["status"],
        "duplicate"
    );
    let mut changed = body.clone();
    changed["seats"][0]["result"] = json!("loss");
    assert_eq!(
        put(&state, STRATEGO, local, changed).await.0,
        StatusCode::CONFLICT
    );
    // The same local_ref from another game is a different game.
    assert_eq!(
        put(&state, SORRY, local, body.clone()).await.1["status"],
        "stored"
    );
    assert_eq!(
        put(&state, "wrong", local, body.clone()).await.0,
        StatusCode::UNAUTHORIZED
    );
    let mut invalid = body.clone();
    invalid["end"] = json!("abandoned");
    assert_eq!(
        put(&state, STRATEGO, Uuid::new_v4(), invalid).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut duplicate_seat = body.clone();
    duplicate_seat["seats"][1]["seat"] = json!(0);
    assert_eq!(
        put(&state, STRATEGO, Uuid::new_v4(), duplicate_seat)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let token = bearer(&state, a).await;
    let items = list(&state, &token, "").await["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(items.len(), 2);
    let feed = call(
        &state,
        "GET",
        "/v1/me/activity?kind=game_finished",
        None,
        &token,
    )
    .await
    .1;
    assert_eq!(feed["items"].as_array().unwrap().len(), 2);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM history_entries")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rows, 4);
}

#[sqlx::test(migrations = "./migrations")]
async fn only_full_accounts_get_history_and_logged_out_games_store_nothing_personal(db: PgPool) {
    let state = setup(db).await;
    let full = account(&state, "full").await;
    let guest = account(&state, "guest").await;
    let strategy_bot = bot(&state, "stratego", "stratego-general").await;
    let foreign_bot = bot(&state, "sorry", "Greedy").await;
    let local = Uuid::new_v4();
    let mut seats = vec![
        seat(0, Some(full), "full", "win"),
        seat(1, Some(guest), "full", "loss"),
        seat(2, Some(Uuid::new_v4()), "full", "loss"),
        seat(3, None, "anonymous", "loss"),
        json!({"seat":4,"account_id":strategy_bot,"kind":"bot","bot":{"strategy":"stratego-general","version":"1","difficulty":"general"},"result":"loss","end":"completed"}),
        json!({"seat":5,"account_id":foreign_bot,"kind":"bot","bot":{"strategy":"Greedy"},"result":"loss","end":"completed"}),
    ];
    assert_eq!(
        put(
            &state,
            STRATEGO,
            local,
            report(seats.clone(), "2026-01-01T00:10:00Z")
        )
        .await
        .0,
        StatusCode::OK
    );
    let kinds: Vec<(i32, Option<Uuid>, String)> =
        sqlx::query_as("SELECT seat,account_id,kind FROM history_players ORDER BY seat")
            .fetch_all(&state.db)
            .await
            .unwrap();
    assert_eq!(kinds[0], (0, Some(full), "full".into()));
    assert_eq!(kinds[1], (1, None, "guest".into()));
    assert_eq!(kinds[2], (2, None, "anonymous".into()));
    assert_eq!(kinds[4], (4, Some(strategy_bot), "bot".into()));
    assert_eq!(kinds[5], (5, None, "bot".into()));
    let owners: Vec<Uuid> = sqlx::query_scalar("SELECT account_id FROM history_entries")
        .fetch_all(&state.db)
        .await
        .unwrap();
    assert_eq!(owners, vec![full]);
    let guest_token = bearer(&state, guest).await;
    assert!(
        list(&state, &guest_token, "").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    // A game where nobody was signed in creates no personal rows at all.
    for s in &mut seats {
        s["account_id"] = Value::Null;
        if s["kind"] == "full" {
            s["kind"] = json!("anonymous");
        }
    }
    seats.truncate(4);
    assert_eq!(
        put(
            &state,
            STRATEGO,
            Uuid::new_v4(),
            report(seats, "2026-01-01T00:20:00Z")
        )
        .await
        .1["status"],
        "ignored"
    );
    // A matchmade guest reported as `full` is downgraded, so nothing is stored either.
    let mislabeled = report(
        vec![
            seat(0, Some(guest), "full", "win"),
            seat(1, None, "anonymous", "loss"),
        ],
        "2026-01-01T00:30:00Z",
    );
    assert_eq!(
        put(&state, STRATEGO, Uuid::new_v4(), mislabeled).await.1["status"],
        "ignored"
    );
    let games: i64 = sqlx::query_scalar("SELECT count(*) FROM history_games")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(games, 1);
    let entries: i64 = sqlx::query_scalar("SELECT count(*) FROM history_entries")
        .fetch_one(&state.db)
        .await
        .unwrap();
    let finished: i64 =
        sqlx::query_scalar("SELECT count(*) FROM activity WHERE kind='game_finished'")
            .fetch_one(&state.db)
            .await
            .unwrap();
    assert_eq!((entries, finished), (1, 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn history_is_private_to_its_owner(db: PgPool) {
    let state = setup(db).await;
    let a = account(&state, "full").await;
    let b = account(&state, "full").await;
    let outsider = account(&state, "full").await;
    let local = Uuid::new_v4();
    put(
        &state,
        STRATEGO,
        local,
        report(
            vec![
                seat(0, Some(a), "full", "win"),
                seat(1, Some(b), "full", "loss"),
            ],
            "2026-01-01T00:10:00Z",
        ),
    )
    .await;
    let a_token = bearer(&state, a).await;
    let o_token = bearer(&state, outsider).await;
    let id = list(&state, &a_token, "").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let detail = call(
        &state,
        "GET",
        &format!("/v1/me/history/{id}"),
        None,
        &a_token,
    )
    .await;
    assert_eq!(detail.0, StatusCode::OK);
    assert_eq!(
        detail.1["replay_url"],
        format!("https://games.example.test/stratego/replay/{local}")
    );
    assert_eq!(
        call(
            &state,
            "GET",
            &format!("/v1/me/history/{id}"),
            None,
            &o_token
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(
        list(&state, &o_token, "").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        call(&state, "GET", "/v1/me/activity", None, &o_token)
            .await
            .1["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        call(&state, "GET", "/v1/me/history", None, "not-a-token")
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    // Opening a finished match, then reading another player's profile, reveals no games.
    sqlx::query("INSERT INTO matches(id,game_id,local_ref,pool,rules_version,source,time_control,open_payload,open_eligibility,room_code,status) VALUES(gen_random_uuid(),'stratego',$1,'stratego:casual','2','room','{}','{}','{}','R','finished')")
        .bind(local).execute(&state.db).await.unwrap();
    sqlx::query("INSERT INTO match_players(match_id,seat,account_id,bot_at_open,rated) SELECT id,0,$1,false,false FROM matches WHERE local_ref=$2")
        .bind(a).bind(local).execute(&state.db).await.unwrap();
    let public = call(&state, "GET", &format!("/v1/profiles/{a}"), None, &o_token)
        .await
        .1;
    assert_eq!(public["recent_games"], json!([]));
    let own = call(&state, "GET", &format!("/v1/profiles/{a}"), None, &a_token)
        .await
        .1;
    assert_eq!(own["recent_games"].as_array().unwrap().len(), 1);
    // Deleting the account removes the owner's rows and leaves an anonymous seat.
    let mut conn = state.db.acquire().await.unwrap();
    accounts_server::history::forget(&mut conn, a)
        .await
        .unwrap();
    assert!(
        list(&state, &a_token, "").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let b_token = bearer(&state, b).await;
    assert_eq!(
        list(&state, &b_token, "").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn filters_sorting_and_cursor_pagination(db: PgPool) {
    let state = setup(db).await;
    let me = account(&state, "full").await;
    let rival = account(&state, "full").await;
    let general = bot(&state, "pandemic", "Planner").await;
    for i in 0..30 {
        let ended = format!("2026-02-{:02}T12:00:00Z", i % 28 + 1);
        let (credential, body) = if i % 3 == 0 {
            let mut body = report(
                vec![
                    json!({"seat":0,"account_id":me,"kind":"full","result":if i%2==0{"win"}else{"loss"},"end":"completed","score":(i % 5) as f64,"scores":{"cures":(i%5) as f64,"outbreaks":(i%8) as f64},"side":"Medic"}),
                    json!({"seat":1,"account_id":general,"kind":"bot","bot":{"strategy":"Planner","difficulty":"heroic"},"result":if i%2==0{"win"}else{"loss"},"end":"completed"}),
                ],
                &ended,
            );
            body["score_order"] = json!("desc");
            body["facets"] = json!({"difficulty":"heroic","players":2});
            (PANDEMIC, body)
        } else {
            let mut body = report(
                vec![
                    seat(0, Some(me), "full", if i % 2 == 0 { "win" } else { "loss" }),
                    seat(
                        1,
                        Some(rival),
                        "full",
                        if i % 2 == 0 { "loss" } else { "win" },
                    ),
                ],
                &ended,
            );
            body["duration_secs"] = json!(i * 10);
            (STRATEGO, body)
        };
        assert_eq!(
            put(&state, credential, Uuid::new_v4(), body).await.0,
            StatusCode::OK
        );
    }
    let token = bearer(&state, me).await;
    // Walk every page in default (newest-first) order without gaps or repeats.
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let q = match &cursor {
            Some(c) => format!("limit=7&cursor={c}"),
            None => "limit=7".into(),
        };
        let page = list(&state, &token, &q).await;
        for item in page["items"].as_array().unwrap() {
            seen.push((
                item["ended_at"].as_str().unwrap().to_owned(),
                item["id"].as_str().unwrap().to_owned(),
            ));
        }
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_owned()),
            None => break,
        }
    }
    assert_eq!(seen.len(), 30);
    let mut sorted = seen.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(seen, sorted);
    let count = |v: Value| v["items"].as_array().unwrap().len();
    assert_eq!(
        count(list(&state, &token, "game=pandemic&limit=100").await),
        10
    );
    assert_eq!(
        count(list(&state, &token, "game=stratego&result=win&limit=100").await),
        10
    );
    assert_eq!(
        count(list(&state, &token, &format!("opponent={rival}&limit=100")).await),
        20
    );
    assert_eq!(count(list(&state, &token, "vs=bot&limit=100").await), 10);
    assert_eq!(count(list(&state, &token, "vs=human&limit=100").await), 20);
    assert_eq!(
        count(list(&state, &token, "difficulty=heroic&limit=100").await),
        10
    );
    assert_eq!(
        count(list(&state, &token, "f.side=Medic&f.players=2&limit=100").await),
        10
    );
    assert_eq!(
        count(list(&state, &token, "smax.outbreaks=3&limit=100").await),
        6
    );
    assert_eq!(
        count(
            list(
                &state,
                &token,
                "from=2026-02-01T00:00:00Z&to=2026-02-03T00:00:00Z&limit=100"
            )
            .await
        ),
        4
    );
    assert_eq!(count(list(&state, &token, "rated=true").await), 0);
    // Score sort only covers scored games and pages stably over ties.
    let first = list(&state, &token, "sort=score&order=desc&limit=4").await;
    let scores = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["score"].as_f64().unwrap())
        .collect::<Vec<_>>();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]));
    let mut total = scores.len();
    let mut next = first["next_cursor"].as_str().map(str::to_owned);
    while let Some(c) = next {
        let page = list(
            &state,
            &token,
            &format!("sort=score&order=desc&limit=4&cursor={c}"),
        )
        .await;
        total += count(page.clone());
        next = page["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(total, 10);
    let by_duration = list(
        &state,
        &token,
        "sort=duration&order=asc&game=stratego&limit=3",
    )
    .await;
    let c = by_duration["next_cursor"].as_str().unwrap();
    assert_eq!(
        call(
            &state,
            "GET",
            &format!("/v1/me/history?sort=ended_at&cursor={c}"),
            None,
            &token
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(&state, "GET", "/v1/me/history?cursor=garbage", None, &token)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        call(&state, "GET", "/v1/me/history?f.Bad-Key=1", None, &token)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let filters = call(&state, "GET", "/v1/me/history/filters", None, &token)
        .await
        .1;
    assert_eq!(filters["games"].as_array().unwrap().len(), 2);
    assert_eq!(filters["difficulties"], json!(["heroic"]));
    assert_eq!(filters["opponents"].as_array().unwrap().len(), 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn matches_from_older_games_become_history_and_reports_replace_them(db: PgPool) {
    let state = setup(db).await;
    let a = account(&state, "full").await;
    let b = account(&state, "full").await;
    let local = Uuid::new_v4();
    let open = json!({"pool":"stratego:casual","rules_version":"2","source":"room","room_code":"TEST","seats":[{"seat":0,"account_id":a},{"seat":1,"account_id":b}]});
    assert_eq!(
        call(
            &state,
            "PUT",
            &format!("/internal/v1/matches/{local}"),
            Some(open),
            STRATEGO
        )
        .await
        .0,
        StatusCode::OK
    );
    call(
        &state,
        "POST",
        &format!("/internal/v1/matches/{local}/seat-outcomes"),
        Some(json!({"seat":1,"kind":"resign","place":null,"at":"2026-01-01T00:05:00Z"})),
        STRATEGO,
    )
    .await;
    let payload = json!({"placements":[{"seat":0,"place":1},{"seat":1,"place":2}],"ended_at":"2026-01-01T00:05:00Z","duration_secs":300,"moves":20});
    assert_eq!(
        call(
            &state,
            "POST",
            &format!("/internal/v1/matches/{local}/result"),
            Some(json!({"payload":payload})),
            STRATEGO
        )
        .await
        .0,
        StatusCode::OK
    );
    let token = bearer(&state, a).await;
    let items = list(&state, &token, "").await["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["result"], "win");
    assert_eq!(items[0]["end"], "opponent_forfeit");
    let b_items = list(&state, &bearer(&state, b).await, "").await["items"].clone();
    assert_eq!(b_items[0]["end"], "forfeit");
    let mut body = report(
        vec![
            seat(0, Some(a), "full", "win"),
            seat(1, Some(b), "full", "loss"),
        ],
        "2026-01-01T00:05:00Z",
    );
    body["seats"][1]["end"] = json!("forfeit");
    body["seats"][0]["end"] = json!("opponent_forfeit");
    assert_eq!(
        put(&state, STRATEGO, local, body.clone()).await.1["status"],
        "stored"
    );
    assert_eq!(
        put(&state, STRATEGO, local, body).await.1["status"],
        "duplicate"
    );
    let detail_id = list(&state, &token, "").await["items"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let detail = call(
        &state,
        "GET",
        &format!("/v1/me/history/{detail_id}"),
        None,
        &token,
    )
    .await
    .1;
    assert_eq!(detail["source"], "report");
    assert_eq!(detail["metadata"]["end_reason"], "flag_captured");
    let finished: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM activity WHERE kind='game_finished' AND account_id=$1",
    )
    .bind(a)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(finished, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn social_actions_appear_only_in_the_actors_feed(db: PgPool) {
    let state = setup(db).await;
    let a = account(&state, "full").await;
    let b = account(&state, "full").await;
    let c = account(&state, "full").await;
    let (ta, tb, tc) = (
        bearer(&state, a).await,
        bearer(&state, b).await,
        bearer(&state, c).await,
    );
    let kinds = |v: Value| {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        call(&state, "POST", "/v1/friends", Some(json!({"to":b})), &ta)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        call(
            &state,
            "POST",
            &format!("/v1/friends/{a}/accept"),
            None,
            &tb
        )
        .await
        .0,
        StatusCode::OK
    );
    call(&state, "DELETE", &format!("/v1/friends/{b}"), None, &ta).await;
    call(&state, "POST", "/v1/friends", Some(json!({"to":c})), &ta).await;
    call(&state, "DELETE", &format!("/v1/friends/{a}"), None, &tc).await;
    call(&state, "POST", "/v1/friends", Some(json!({"to":c})), &ta).await;
    call(&state, "DELETE", &format!("/v1/friends/{c}"), None, &ta).await;
    call(&state, "PUT", &format!("/v1/blocks/{c}"), None, &ta).await;
    call(&state, "DELETE", &format!("/v1/blocks/{c}"), None, &ta).await;
    let feed = call(&state, "GET", "/v1/me/activity", None, &ta).await.1;
    assert_eq!(
        kinds(feed.clone()),
        [
            "unblocked",
            "blocked",
            "friend_request_canceled",
            "friend_request_sent",
            "friend_request_sent",
            "friend_removed",
            "friend_accepted",
            "friend_request_sent"
        ]
    );
    assert_eq!(feed["items"][0]["other"]["id"], json!(c));
    assert_eq!(
        kinds(call(&state, "GET", "/v1/me/activity", None, &tb).await.1),
        ["friend_accepted", "friend_request_received"]
    );
    // The decliner sees the decline; the requester is never told.
    assert_eq!(
        kinds(call(&state, "GET", "/v1/me/activity", None, &tc).await.1),
        [
            "friend_request_received",
            "friend_declined",
            "friend_request_received"
        ]
    );
    let page = call(&state, "GET", "/v1/me/activity?limit=3", None, &ta)
        .await
        .1;
    let next = page["next_cursor"].as_str().unwrap();
    let rest = call(
        &state,
        "GET",
        &format!("/v1/me/activity?limit=10&cursor={next}"),
        None,
        &ta,
    )
    .await
    .1;
    assert_eq!(rest["items"].as_array().unwrap().len(), 5);
}
