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

const SKYJO: &str = "skyjo-test-credential-256-bit-value";

async fn setup(db: PgPool) -> AppState {
    let mut games = Vec::new();
    for (id, name) in [
        ("skyjo", "Skyjo"),
        ("flip7", "Flip 7"),
        ("fivecrowns", "Five Crowns"),
        ("stratego", "Stratego"),
    ] {
        sqlx::query(
            "INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$2,$3,$4)",
        )
        .bind(id)
        .bind(name)
        .bind(format!("https://games.example.test/{id}"))
        .bind(Sha256::digest(format!("{id}-{SKYJO}").as_bytes()).to_vec())
        .execute(&db)
        .await
        .unwrap();
        games.push(GameConfig {
            id: id.into(),
            display_name: name.into(),
            url: format!("https://games.example.test/{id}"),
            credential_file: "unused".into(),
        });
    }
    let origin = "https://games.example.test".to_string();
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

fn sheet(game: &str, id: Uuid, rounds: &[[i64; 3]]) -> Value {
    json!({"version":1,"kind":"manual","game":game,"id":id,
        "startedAt":"2026-12-01T18:00:00Z","finishedAt":"2026-12-01T19:00:00Z",
        "players":[{"seatId":"s1","name":"Ada"},{"seatId":"s2","name":"Bo"},{"seatId":"s3","name":"Cy"}],
        "rounds":rounds.iter().map(|r| json!({"scores":{"s1":r[0],"s2":r[1],"s3":r[2]},"raw":{"s1":r[0]},"wentOut":null,"doubled":false})).collect::<Vec<_>>(),
        "result":{"winners":["s1"]}})
}
async fn history(state: &AppState, token: &str, query: &str) -> Value {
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
fn token_of(url: &str) -> String {
    let (base, token) = url.split_once('#').unwrap();
    assert_eq!(base, "https://games.example.test/accounts/manual/claim");
    token.to_owned()
}

#[sqlx::test(migrations = "./migrations")]
async fn recorder_saves_updates_and_deletes_a_manual_game(db: PgPool) {
    let state = setup(db).await;
    let me = account(&state, "full").await;
    let token = bearer(&state, me).await;
    let id = Uuid::new_v4();
    let body = json!({"game":sheet("skyjo",id,&[[10,5,5],[3,4,4]]),"recorder_seat":"s2"});
    let (status, saved) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(body.clone()),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["status"], "stored");
    let game = &saved["game"];
    assert_eq!(game["client_id"], json!(id));
    assert_eq!(game["winners"], json!(["s2", "s3"]));
    assert_eq!(game["players"][0]["total"], 13);
    assert_eq!(game["players"][0]["place"], 3);
    assert_eq!(game["players"][1]["status"], "recorder");
    let history_id = game["id"].as_str().unwrap().to_owned();

    // Saving again is a no-op.
    let (_, again) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(body.clone()),
        &token,
    )
    .await;
    assert_eq!(again["status"], "unchanged");
    assert_eq!(again["game"]["id"], json!(history_id));

    let list = history(&state, &token, "").await;
    let item = &list["items"][0];
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert_eq!(item["source"], "manual");
    assert_eq!(item["rated"], false);
    assert_eq!(item["replay_url"], Value::Null);
    assert_eq!(item["replay"]["available"], false);
    assert_eq!(item["result"], "draw");
    assert_eq!(item["score"], 9.0);
    assert_eq!(item["score_order"], "asc");
    assert_eq!(item["facets"]["mode"], "manual");
    assert_eq!(item["recorded_by"]["id"], json!(me));
    assert_eq!(item["players"][0]["name"], "Ada");
    assert_eq!(item["players"][0]["kind"], "anonymous");
    let filtered = history(&state, &token, "f.mode=manual").await;
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);

    let (_, detail) = call(
        &state,
        "GET",
        &format!("/v1/me/history/{history_id}"),
        None,
        &token,
    )
    .await;
    assert_eq!(detail["source"], "manual");
    assert_eq!(detail["manual"]["rounds"][0]["scores"]["s1"], 10);

    // An edit updates the same game; the server's totals win over the client's result.
    let edited = json!({"game":sheet("skyjo",id,&[[1,5,5],[3,4,4]]),"recorder_seat":"s2"});
    let (_, updated) = call(&state, "POST", "/v1/me/manual-games", Some(edited), &token).await;
    assert_eq!(updated["status"], "updated");
    assert_eq!(updated["game"]["id"], json!(history_id));
    assert_eq!(updated["game"]["winners"], json!(["s1"]));
    let list = history(&state, &token, "").await;
    assert_eq!(list["items"][0]["result"], "loss");
    assert_eq!(list["items"][0]["place"], 2);

    let (_, listed) = call(&state, "GET", "/v1/me/manual-games", None, &token).await;
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    let (_, one) = call(
        &state,
        "GET",
        &format!("/v1/me/manual-games/{id}"),
        None,
        &token,
    )
    .await;
    assert_eq!(one["record"]["id"], json!(id));

    // Never rated, so nothing reaches ratings or matches.
    let rated: i64 = sqlx::query_scalar("SELECT count(*) FROM ratings")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(rated, 0);

    let (_, deleted) = call(
        &state,
        "DELETE",
        &format!("/v1/me/manual-games/{id}"),
        None,
        &token,
    )
    .await;
    assert_eq!(deleted["deleted"], true);
    assert!(
        history(&state, &token, "").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let (_, again) = call(
        &state,
        "DELETE",
        &format!("/v1/me/manual-games/{id}"),
        None,
        &token,
    )
    .await;
    assert_eq!(again["deleted"], false);
}

#[sqlx::test(migrations = "./migrations")]
async fn saving_is_strict_and_limited_to_saved_accounts(db: PgPool) {
    let state = setup(db).await;
    let me = account(&state, "full").await;
    let token = bearer(&state, me).await;
    let guest = account(&state, "guest").await;
    let guest_token = bearer(&state, guest).await;
    let id = Uuid::new_v4();
    let good = sheet("flip7", id, &[[100, 150, 50], [120, 60, 0]]);
    let (status, body) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({ "game": good })),
        &guest_token,
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("full_account_required"))
    );
    let mut unknown = good.clone();
    unknown["game"] = json!("stratego");
    let mut fraction = good.clone();
    fraction["rounds"][0]["scores"]["s1"] = json!(1.5);
    for (game, seat, code) in [
        (unknown, None, "unknown_game"),
        (fraction, None, "invalid_manual_score"),
        (good.clone(), Some("s9"), "invalid_recorder_seat"),
    ] {
        let (status, body) = call(
            &state,
            "POST",
            "/v1/me/manual-games",
            Some(json!({"game":game,"recorder_seat":seat})),
            &token,
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert_eq!(body["error"], code);
    }
    let (_, saved) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({ "game": good })),
        &token,
    )
    .await;
    assert_eq!(saved["game"]["winners"], json!(["s1"]));
    assert_eq!(saved["game"]["score_order"], "desc");
    // Same id, another game: refused rather than rewritten.
    let other = sheet("skyjo", id, &[[1, 2, 3]]);
    let (status, _) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({ "game": other })),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    // The history reference is the server's own, never the client's id.
    let local: Uuid = sqlx::query_scalar("SELECT local_ref FROM history_games")
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_ne!(local, id);
}

#[sqlx::test(migrations = "./migrations")]
async fn claim_links_add_the_game_to_other_players_histories(db: PgPool) {
    let state = setup(db).await;
    let recorder = account(&state, "full").await;
    let rt = bearer(&state, recorder).await;
    let bo = account(&state, "full").await;
    let bt = bearer(&state, bo).await;
    let cy = account(&state, "full").await;
    let ct = bearer(&state, cy).await;
    let guest = account(&state, "guest").await;
    let gt = bearer(&state, guest).await;
    let id = Uuid::new_v4();
    call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({"game":sheet("fivecrowns",id,&[[10,5,5],[3,4,4]]),"recorder_seat":"s1"})),
        &rt,
    )
    .await;
    let (status, links) = call(
        &state,
        "POST",
        &format!("/v1/me/manual-games/{id}/claim-links"),
        None,
        &rt,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{links}");
    let links = links["links"].as_array().unwrap().clone();
    assert_eq!(
        links
            .iter()
            .map(|l| l["seat_id"].clone())
            .collect::<Vec<_>>(),
        vec![json!("s2"), json!("s3")]
    );
    let bo_link = token_of(links[0]["url"].as_str().unwrap());
    let cy_link = token_of(links[1]["url"].as_str().unwrap());
    // Only the hash is stored.
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM manual_seats WHERE claim_hash=$1")
        .bind(bo_link.as_bytes())
        .fetch_one(&state.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);

    let (_, check) = call(
        &state,
        "POST",
        "/v1/manual-claims/check",
        Some(json!({ "token": bo_link })),
        &bt,
    )
    .await;
    assert_eq!(check["seat_id"], "s2");
    assert_eq!(check["can_claim"], true);
    assert!(check["recorded_by"]["name"].is_string());
    let (_, check) = call(
        &state,
        "POST",
        "/v1/manual-claims/check",
        Some(json!({ "token": bo_link })),
        &gt,
    )
    .await;
    assert_eq!(check["reason"], "full_account_required");
    let (status, _) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": bo_link })),
        &gt,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // The recorder already holds a seat in this game.
    let (status, body) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": bo_link })),
        &rt,
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::CONFLICT, Some("already_in_game"))
    );

    let (status, claimed) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": bo_link })),
        &bt,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let history_id = claimed["history_id"].as_str().unwrap().to_owned();
    // Single use.
    let (status, body) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": bo_link })),
        &ct,
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("claim_link_invalid"))
    );
    // One seat per account per game.
    let (status, _) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": cy_link })),
        &bt,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let bo_history = history(&state, &bt, "").await;
    let item = &bo_history["items"][0];
    assert_eq!(item["seat"], 1);
    assert_eq!(item["source"], "manual");
    assert_eq!(item["recorded_by"]["id"], json!(recorder));
    assert_eq!(item["players"][0]["account_id"], json!(recorder));
    let recorder_history = history(&state, &rt, &format!("opponent={bo}")).await;
    assert_eq!(recorder_history["items"].as_array().unwrap().len(), 1);
    let (_, summary) = call(
        &state,
        "GET",
        &format!("/v1/me/manual-games/{id}"),
        None,
        &rt,
    )
    .await;
    assert_eq!(summary["players"][1]["status"], "claimed");
    assert_eq!(summary["players"][1]["account"]["id"], json!(bo));
    assert_eq!(summary["players"][2]["status"], "link_pending");

    // Edits keep claims.
    call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({"game":sheet("fivecrowns",id,&[[10,5,6],[3,4,4]]),"recorder_seat":"s1"})),
        &rt,
    )
    .await;
    assert_eq!(history(&state, &bt, "").await["items"][0]["result"], "win");
    // The recorder cannot take a claimed seat.
    let (status, _) = call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({"game":sheet("fivecrowns",id,&[[10,5,6],[3,4,4]]),"recorder_seat":"s2"})),
        &rt,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Revoked links stop working.
    let (_, revoked) = call(
        &state,
        "DELETE",
        &format!("/v1/me/manual-games/{id}/claim-links?seat=s3"),
        None,
        &rt,
    )
    .await;
    assert_eq!(revoked["revoked"], 1);
    let (status, _) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": cy_link })),
        &ct,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Expired links too.
    let (_, links) = call(
        &state,
        "POST",
        &format!("/v1/me/manual-games/{id}/claim-links"),
        Some(json!({"seats":["s3"]})),
        &rt,
    )
    .await;
    let fresh = token_of(links["links"][0]["url"].as_str().unwrap());
    sqlx::query("UPDATE manual_seats SET claim_expires_at=now()-interval '1 second' WHERE claim_hash IS NOT NULL")
        .execute(&state.db).await.unwrap();
    let (status, _) = call(
        &state,
        "POST",
        "/v1/manual-claims/claim",
        Some(json!({ "token": fresh })),
        &ct,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Claimed seats get no new link.
    let (status, _) = call(
        &state,
        "POST",
        &format!("/v1/me/manual-games/{id}/claim-links"),
        Some(json!({"seats":["s2"]})),
        &rt,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // The claimer can leave; the recorder must delete instead.
    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/v1/me/history/{history_id}"),
        None,
        &rt,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/v1/me/history/{history_id}"),
        None,
        &bt,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        history(&state, &bt, "").await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let activity: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM activity WHERE account_id=$1 AND kind='game_finished'",
    )
    .bind(bo)
    .fetch_one(&state.db)
    .await
    .unwrap();
    assert_eq!(activity, 0);
    assert_eq!(
        history(&state, &rt, "").await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn verified_history_reports_cannot_touch_manual_games(db: PgPool) {
    let state = setup(db).await;
    let me = account(&state, "full").await;
    let token = bearer(&state, me).await;
    let id = Uuid::new_v4();
    call(
        &state,
        "POST",
        "/v1/me/manual-games",
        Some(json!({"game":sheet("skyjo",id,&[[1,2,3]]),"recorder_seat":"s1"})),
        &token,
    )
    .await;
    let local: Uuid = sqlx::query_scalar("SELECT local_ref FROM history_games")
        .fetch_one(&state.db)
        .await
        .unwrap();
    let report = json!({"schema":1,"ended_at":"2026-12-01T19:00:00Z","duration_secs":60,"moves":1,
        "end":"completed","rated":false,"rules_version":"1",
        "seats":[{"seat":0,"account_id":me,"kind":"full","result":"win","end":"completed"}],
        "replay":{"available":true}});
    let (status, _) = call(
        &state,
        "PUT",
        &format!("/internal/v1/history/{local}"),
        Some(report),
        &format!("skyjo-{SKYJO}"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
