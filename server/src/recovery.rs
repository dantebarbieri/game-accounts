//! Single-use links that let a saved account add a passkey on this host. The page
//! reads the token from the URL fragment, which browsers never send in a request.
use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    auth::{self, AuthState},
    error::{ApiError, ApiResult},
    oauth, passkeys,
};

/// Returns the token, which is not stored. Replaces the account's previous link.
pub async fn create(db: &PgPool, account: Uuid) -> anyhow::Result<String> {
    let token = auth::random_token();
    let mut tx = db.begin().await?;
    let created = sqlx::query(
        "INSERT INTO recovery_links(account_id,token_hash,expires_at)
         SELECT id,$2,now()+interval '7 days' FROM accounts
         WHERE id=$1 AND kind='full' AND status='active'
         ON CONFLICT(account_id) DO UPDATE SET token_hash=excluded.token_hash,
         expires_at=excluded.expires_at,created_at=now()",
    )
    .bind(account)
    .bind(auth::hash(&token))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    anyhow::ensure!(created == 1, "full active account not found");
    crate::admin::audit(
        &mut tx,
        None,
        "recovery_link_created",
        &account.to_string(),
        json!({}),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    tx.commit().await?;
    Ok(token)
}

pub fn router() -> Router<AuthState> {
    Router::new()
        .route("/v1/auth/recover/check", post(check))
        .route("/v1/auth/recover/start", post(start))
}

/// No `Debug`: the token must not reach a log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    token: String,
}

fn invalid() -> ApiError {
    auth::bad("recovery_link_invalid")
}

async fn find(
    state: &AuthState,
    peer: SocketAddr,
    headers: &HeaderMap,
    token: &str,
) -> ApiResult<(Uuid, String)> {
    auth::class_a(state, headers)?;
    let ip = auth::client_ip(state, peer, headers)?;
    let mut tx = state.db.begin().await?;
    let allowed = crate::legacy::count_attempt(
        &mut tx,
        "recovery-ip",
        &crate::legacy::subject(state, "recovery-ip", &ip.to_string()),
        3600,
        60,
    )
    .await?;
    tx.commit().await?;
    if !allowed {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "recovery_throttled".into(),
        ));
    }
    sqlx::query_as(
        "SELECT a.id,a.name::text FROM recovery_links r JOIN accounts a ON a.id=r.account_id
         WHERE r.token_hash=$1 AND r.expires_at>now() AND a.kind='full' AND a.status='active'",
    )
    .bind(auth::hash(token))
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(invalid)
}

/// Shows whose link it is without using it up.
async fn check(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Link>,
) -> ApiResult<Response> {
    let (_, name) = find(&state, peer, &headers, &body.token).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"name":name})),
    )
        .into_response())
}

/// Continues at `/v1/auth/passkeys/register/finish`, like every new passkey.
async fn start(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<Link>,
) -> ApiResult<Response> {
    let (id, name) = find(&state, peer, &headers, &body.token).await?;
    let (flow, binding) =
        oauth::insert_flow(&state, "recover", None, Some(id), "passkey-register", "/").await?;
    let link = Some(auth::hash(&body.token));
    passkeys::begin_registration(&state, flow, &binding, id, name, link).await
}

/// Called in the transaction that stores the passkey, so of two people finishing with
/// one link only the first gets in, and a failed attempt leaves the link usable.
pub async fn consume(
    tx: &mut Transaction<'_, Postgres>,
    account: Uuid,
    link: &[u8],
) -> ApiResult<()> {
    let used = sqlx::query(
        "DELETE FROM recovery_links WHERE account_id=$1 AND token_hash=$2 AND expires_at>now()",
    )
    .bind(account)
    .bind(link)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if used != 1 {
        return Err(invalid());
    }
    crate::admin::audit(
        tx,
        Some(account),
        "recovery_link_used",
        &account.to_string(),
        json!({}),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    async fn post(state: &AuthState, path: &str, body: Value, cookies: &str) -> Response {
        auth::router(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .extension(ConnectInfo(
                        "203.0.113.12:54321".parse::<SocketAddr>().unwrap(),
                    ))
                    .header(header::ORIGIN, &state.public_origin)
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, cookies)
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    async fn read(response: Response) -> (StatusCode, String, Value) {
        let status = response.status();
        let cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().split(';').next().unwrap())
            .collect::<Vec<_>>()
            .join("; ");
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        (status, cookies, serde_json::from_slice(&bytes).unwrap())
    }
    async fn check(state: &AuthState, token: &str) -> (StatusCode, Value) {
        let body = json!({"token":token});
        let (status, _, value) = read(post(state, "/v1/auth/recover/check", body, "").await).await;
        (status, value)
    }
    /// Everything up to the finish request: its body and the flow cookie.
    async fn register(state: &AuthState, token: &str) -> (Value, String) {
        use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
        let body = json!({"token":token});
        let (status, cookies, start) =
            read(post(state, "/v1/auth/recover/start", body, "").await).await;
        assert_eq!(status, StatusCode::OK, "{start}");
        assert_eq!(start["publicKey"]["rp"]["id"], state.rp_id);
        assert_eq!(start["publicKey"]["excludeCredentials"], json!([]));
        let mut options = json!({"publicKey":start["publicKey"]});
        // The software token cannot store resident keys.
        options["publicKey"]["authenticatorSelection"]["residentKey"] = json!("discouraged");
        options["publicKey"]["authenticatorSelection"]["requireResidentKey"] = json!(false);
        let credential = WebauthnAuthenticator::new(SoftPasskey::new(true))
            .do_registration(
                url::Url::parse(&state.public_origin).unwrap(),
                serde_json::from_value(options).unwrap(),
            )
            .unwrap();
        (json!({"id":start["id"],"credential":credential}), cookies)
    }
    async fn finish(
        state: &AuthState,
        (body, cookies): &(Value, String),
    ) -> (StatusCode, String, Value) {
        read(
            post(
                state,
                "/v1/auth/passkeys/register/finish",
                body.clone(),
                cookies,
            )
            .await,
        )
        .await
    }
    /// A saved account with a passkey from the old host and a live session.
    async fn saved(state: &AuthState) -> (Uuid, String) {
        let mut tx = state.db.begin().await.unwrap();
        let mut account = auth::create_guest(&mut tx).await.unwrap();
        sqlx::query("UPDATE accounts SET kind='full' WHERE id=$1")
            .bind(account.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        account.kind = "full".into();
        sqlx::query("INSERT INTO passkeys(cred_id,account_id,passkey) VALUES($2,$1,'{}')")
            .bind(account.id)
            .bind(account.id.as_bytes().as_slice())
            .execute(&mut *tx)
            .await
            .unwrap();
        let (_, token, _) = auth::create_session(&mut tx, &account, "current", Some("passkey"))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (account.id, format!("{}={token}", auth::REFRESH_COOKIE))
    }
    async fn count(state: &AuthState, query: &str) -> i64 {
        sqlx::query_scalar(query)
            .fetch_one(&state.db)
            .await
            .unwrap()
    }
    fn cookie(cookies: &str) -> HeaderMap {
        HeaderMap::from_iter([(header::COOKIE, cookies.parse().unwrap())])
    }
    const LINKS: &str = "SELECT count(*) FROM recovery_links";
    const NEW_KEYS: &str = "SELECT count(*) FROM passkeys WHERE rp_id='games.danteb.com'";

    #[sqlx::test(migrations = "./migrations")]
    async fn a_link_adds_one_passkey_and_signs_out_everywhere_else(db: PgPool) {
        let state = auth::tests::state(db);
        state.initialize_keys().await.unwrap();
        let (id, old_session) = saved(&state).await;
        let token = create(&state.db, id).await.unwrap();
        // Looking at the page, or starting and giving up, uses up nothing.
        for _ in 0..3 {
            assert_eq!(check(&state, &token).await.0, StatusCode::OK);
        }
        register(&state, &token).await;
        assert_eq!(count(&state, LINKS).await, 1);
        assert!(
            auth::current_session(&state, &cookie(&old_session))
                .await
                .is_ok()
        );

        let attempt = register(&state, &token).await;
        let mut broken = attempt.clone();
        broken.0["credential"]["response"]["clientDataJSON"] = json!("e30");
        assert_ne!(finish(&state, &broken).await.0, StatusCode::OK);
        assert_eq!(count(&state, LINKS).await, 1);

        let (status, cookies, result) = finish(&state, &attempt).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["account"]["id"], json!(id));
        let (_, account) = auth::current_session(&state, &cookie(&cookies))
            .await
            .unwrap();
        assert_eq!(account.id, id);
        assert!(
            auth::current_session(&state, &cookie(&old_session))
                .await
                .is_err()
        );
        assert_eq!(count(&state, LINKS).await, 0);
        assert_eq!(count(&state, NEW_KEYS).await, 1);
        assert_eq!(count(&state, "SELECT count(*) FROM passkeys").await, 2);
        let used = "SELECT count(*) FROM audit_log WHERE action='recovery_link_used'";
        assert_eq!(count(&state, used).await, 1);

        let (status, value) = check(&state, &token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["error"], "recovery_link_invalid");
        assert_eq!(finish(&state, &attempt).await.0, StatusCode::UNAUTHORIZED);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_one_of_two_people_with_the_same_link_gets_in(db: PgPool) {
        let state = auth::tests::state(db);
        state.initialize_keys().await.unwrap();
        let (id, _) = saved(&state).await;
        let token = create(&state.db, id).await.unwrap();
        let a = register(&state, &token).await;
        let b = register(&state, &token).await;
        let (a, b) = tokio::join!(finish(&state, &a), finish(&state, &b));
        let mut statuses = [a.0, b.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::BAD_REQUEST]);
        assert_eq!(count(&state, NEW_KEYS).await, 1);
        let live = "SELECT count(*) FROM sessions WHERE revoked_at IS NULL";
        assert_eq!(count(&state, live).await, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn replaced_expired_and_foreign_links_stop_working_mid_way(db: PgPool) {
        let state = auth::tests::state(db);
        state.initialize_keys().await.unwrap();
        let (id, _) = saved(&state).await;
        let (other, _) = saved(&state).await;
        let first = create(&state.db, id).await.unwrap();
        let started = register(&state, &first).await;
        let others = create(&state.db, other).await.unwrap();
        let second = create(&state.db, id).await.unwrap();
        assert_ne!(first, second);
        assert_eq!(check(&state, &first).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            finish(&state, &started).await.2["error"],
            "recovery_link_invalid"
        );
        assert_eq!(check(&state, &others).await.0, StatusCode::OK);

        let started = register(&state, &second).await;
        sqlx::query("UPDATE recovery_links SET expires_at=now() WHERE account_id=$1")
            .bind(id)
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(check(&state, &second).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(
            finish(&state, &started).await.2["error"],
            "recovery_link_invalid"
        );

        let started = register(&state, &others).await;
        sqlx::query("UPDATE accounts SET status='suspended' WHERE id=$1")
            .bind(other)
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(check(&state, &others).await.0, StatusCode::BAD_REQUEST);
        assert_eq!(finish(&state, &started).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(count(&state, NEW_KEYS).await, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn the_flow_cannot_be_reached_without_a_link(db: PgPool) {
        let state = auth::tests::state(db);
        let (id, session) = saved(&state).await;
        for (path, body) in [
            (
                "/v1/auth/passkeys/register/start",
                json!({"op":"recover","return_to":"/"}),
            ),
            ("/v1/auth/recover/start", json!({"token":""})),
            ("/v1/auth/recover/start", json!({"token":id})),
        ] {
            let (status, ..) = read(post(&state, path, body, &session).await).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        }
        for _ in 0..58 {
            assert_eq!(check(&state, "guess").await.0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(
            check(&state, "guess").await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
    }
}
