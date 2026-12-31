//! Browser-bound, single-use OAuth authorization-code flows. Provider profile
//! fields other than the immutable subject are deliberately never deserialized.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, jwk::JwkSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    auth::{self, Account, AuthState, FLOW_COOKIE, REFRESH_COOKIE},
    error::{ApiError, ApiResult},
};

#[derive(Clone, Debug, Deserialize)]
pub struct ProviderConfig {
    pub client_id: String,
    pub client_secret: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlowRequest {
    pub op: String,
    pub provider: String,
    pub return_to: String,
    #[cfg(feature = "dev-fake")]
    pub dev_subject: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Flow {
    pub id: Uuid,
    pub op: String,
    pub account_id: Option<Uuid>,
    pub session_id: Option<Uuid>,
    pub browser_binding_hash: Vec<u8>,
    pub pkce_verifier: String,
    pub oidc_nonce: String,
    pub return_to: String,
    pub provider: Option<String>,
    pub ceremony: Option<Value>,
    pub expires_at: DateTime<Utc>,
    pub consumed_at: Option<DateTime<Utc>>,
    pub legacy_user_id: Option<Uuid>,
    pub claim_name: Option<String>,
}

pub fn router() -> Router<AuthState> {
    let router = Router::new()
        .route("/v1/auth/flows", post(start))
        .route("/oauth/callback/{provider}", get(callback));
    #[cfg(feature = "dev-fake")]
    let router = router.route("/dev-fake/authorize", get(dev_fake_authorize));
    router
}

struct Endpoints {
    authorize: &'static str,
    token: &'static str,
    user: Option<&'static str>,
    scope: &'static str,
}

fn endpoints(provider: &str) -> ApiResult<Endpoints> {
    match provider {
        "discord" => Ok(Endpoints {
            authorize: "https://discord.com/oauth2/authorize",
            token: "https://discord.com/api/oauth2/token",
            user: Some("https://discord.com/api/users/@me"),
            scope: "identify",
        }),
        "github" => Ok(Endpoints {
            authorize: "https://github.com/login/oauth/authorize",
            token: "https://github.com/login/oauth/access_token",
            user: Some("https://api.github.com/user"),
            scope: "",
        }),
        "google" => Ok(Endpoints {
            authorize: "https://accounts.google.com/o/oauth2/v2/auth",
            token: "https://oauth2.googleapis.com/token",
            user: None,
            scope: "openid",
        }),
        _ => Err(auth::bad("unsupported_provider")),
    }
}

/// Sign-in may only return to a path on this site: the portal, a known game, or an
/// account page that offers to sign in. The path must already be in the form a browser
/// would resolve it to, which rules out `//host`, backslashes and `..`.
pub fn validate_return_to(state: &AuthState, return_to: &str) -> ApiResult<()> {
    let resolved = url::Url::parse(&state.public_origin)
        .and_then(|origin| origin.join(return_to))
        .ok()
        .filter(|url| {
            return_to.len() <= 2048
                && url.fragment().is_none()
                && url.as_str().strip_prefix(&state.public_origin) == Some(return_to)
        });
    let known = resolved.is_some_and(|url| {
        matches!(
            url.path(),
            "/" | "/accounts/settings" | "/accounts/history" | "/accounts/manual/claim"
        ) || url.path()[1..]
            .split_once('/')
            .is_some_and(|(game, _)| state.games.contains(game))
    });
    if known {
        Ok(())
    } else {
        Err(auth::bad("invalid_return_to"))
    }
}

pub async fn new_flow(
    state: &AuthState,
    headers: &HeaderMap,
    op: &str,
    provider: &str,
    return_to: &str,
) -> ApiResult<(Flow, String)> {
    validate_return_to(state, return_to)?;
    if op == "claim" {
        return crate::legacy::continue_claim(state, headers, provider, return_to).await;
    }
    let (session_id, account_id) = match op {
        "login" | "signup" => (None, None),
        "upgrade" | "link" | "reauth" => {
            let (sid, account) = auth::current_session(state, headers).await?;
            if op == "upgrade" && account.kind != "guest" {
                return Err(auth::bad("not_a_guest"));
            }
            if matches!(op, "link" | "reauth") && account.kind != "full" {
                return Err(auth::bad("full_account_required"));
            }
            if op == "link" {
                auth::require_reauth(state, sid, false).await?;
            }
            (Some(sid), Some(account.id))
        }
        _ => return Err(auth::bad("invalid_operation")),
    };
    insert_flow(state, op, session_id, account_id, provider, return_to).await
}

pub async fn insert_flow(
    state: &AuthState,
    op: &str,
    session_id: Option<Uuid>,
    account_id: Option<Uuid>,
    provider: &str,
    return_to: &str,
) -> ApiResult<(Flow, String)> {
    let binding = auth::random_token();
    let flow = Flow {
        id: Uuid::new_v4(),
        op: op.into(),
        account_id,
        session_id,
        browser_binding_hash: auth::hash(&binding),
        pkce_verifier: auth::random_token(),
        oidc_nonce: auth::random_token(),
        return_to: return_to.into(),
        provider: Some(provider.into()),
        ceremony: None,
        expires_at: Utc::now() + Duration::minutes(10),
        consumed_at: None,
        legacy_user_id: None,
        claim_name: None,
    };
    sqlx::query(
        "INSERT INTO auth_flows(id,op,account_id,session_id,browser_binding_hash,pkce_verifier,
        oidc_nonce,return_to,provider,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(flow.id)
    .bind(&flow.op)
    .bind(flow.account_id)
    .bind(flow.session_id)
    .bind(&flow.browser_binding_hash)
    .bind(&flow.pkce_verifier)
    .bind(&flow.oidc_nonce)
    .bind(&flow.return_to)
    .bind(&flow.provider)
    .bind(flow.expires_at)
    .execute(&state.db)
    .await?;
    Ok((flow, binding))
}

pub async fn lock_flow(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
    id: Uuid,
    provider: &str,
) -> ApiResult<Flow> {
    let flow = sqlx::query_as::<_, Flow>(
        "SELECT id,op,account_id,session_id,browser_binding_hash,
        pkce_verifier,oidc_nonce,return_to,provider,ceremony,expires_at,consumed_at,legacy_user_id,claim_name
        FROM auth_flows WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(auth::unauthorized)?;
    let binding = auth::cookie(headers, FLOW_COOKIE).ok_or_else(auth::unauthorized)?;
    if flow.consumed_at.is_some()
        || flow.expires_at <= Utc::now()
        || flow.provider.as_deref() != Some(provider)
        || !bool::from(auth::hash(binding).ct_eq(&flow.browser_binding_hash))
    {
        return Err(auth::unauthorized());
    }
    Ok(flow)
}

pub async fn check_flow_session(
    state: &AuthState,
    headers: &HeaderMap,
    flow: &Flow,
) -> ApiResult<()> {
    if let Some(expected_sid) = flow.session_id {
        let (sid, account) = auth::current_session(state, headers).await?;
        if sid != expected_sid || Some(account.id) != flow.account_id {
            return Err(auth::unauthorized());
        }
        if flow.op == "link" {
            auth::require_reauth(state, sid, false).await?;
        }
    }
    Ok(())
}

pub async fn consume(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> ApiResult<()> {
    sqlx::query(
        "UPDATE auth_flows SET consumed_at=now(),ceremony=NULL,pkce_verifier='',oidc_nonce=''
        WHERE id=$1 AND consumed_at IS NULL",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn start(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<FlowRequest>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    #[cfg(feature = "dev-fake")]
    if body.provider == "dev-fake" {
        return dev_fake_start(&state, &headers, &body).await;
    }
    let ep = endpoints(&body.provider)?;
    let config = state
        .oauth
        .get(&body.provider)
        .ok_or_else(|| auth::bad("provider_disabled"))?;
    let (flow, binding) =
        new_flow(&state, &headers, &body.op, &body.provider, &body.return_to).await?;
    let mut url = url::Url::parse(ep.authorize).map_err(|_| auth::internal())?;
    let callback = callback_url(&state, &body.provider);
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &config.client_id)
        .append_pair("redirect_uri", &callback)
        .append_pair("scope", ep.scope)
        .append_pair("state", &flow.id.to_string())
        .append_pair("code_challenge", &pkce_challenge(&flow.pkce_verifier))
        .append_pair("code_challenge_method", "S256");
    if body.provider == "google" {
        url.query_pairs_mut().append_pair("nonce", &flow.oidc_nonce);
    }
    let mut response = Json(json!({"id":flow.id,"url":url.as_str()})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        auth::cookie_header(FLOW_COOKIE, &binding, 600)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

fn callback_url(state: &AuthState, provider: &str) -> String {
    format!("{}/accounts/oauth/callback/{provider}", state.public_origin)
}

pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(auth::hash(verifier))
}

#[derive(Deserialize)]
struct Callback {
    state: Uuid,
    code: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    id_token: Option<String>,
    token_type: Option<String>,
}

async fn callback(
    State(state): State<AuthState>,
    Path(provider): Path<String>,
    headers: HeaderMap,
    Query(query): Query<Callback>,
) -> ApiResult<Response> {
    #[cfg(feature = "dev-fake")]
    if provider == "dev-fake" {
        return dev_fake_callback(&state, &headers, query).await;
    }
    if query.error.is_some() {
        return Err(auth::bad("provider_denied"));
    }
    let code = query
        .code
        .filter(|s| !s.is_empty() && s.len() <= 4096)
        .ok_or_else(|| auth::bad("missing_code"))?;
    let ep = endpoints(&provider)?;
    let config = state
        .oauth
        .get(&provider)
        .ok_or_else(|| auth::bad("provider_disabled"))?;
    let mut tx = state.db.begin().await?;
    let flow = lock_flow(&mut tx, &headers, query.state, &provider).await?;
    check_flow_session(&state, &headers, &flow).await?;
    validate_return_to(&state, &flow.return_to)?;
    let redirect_uri = callback_url(&state, &provider);
    let response = state
        .http
        .post(ep.token)
        .header(header::ACCEPT, "application/json")
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect_uri),
            ("client_id", &config.client_id),
            ("client_secret", &config.client_secret),
            ("code_verifier", &flow.pkce_verifier),
        ])
        .send()
        .await
        .map_err(|_| provider_error())?;
    let token: TokenResponse = bounded_json(response).await?;
    let subject = if provider == "google" {
        let id_token = token.id_token.ok_or_else(provider_error)?;
        google_subject(&state, &id_token, &config.client_id, &flow.oidc_nonce).await?
    } else {
        if !token
            .token_type
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
        {
            return Err(provider_error());
        }
        let access = token.access_token.ok_or_else(provider_error)?;
        let response = state
            .http
            .get(ep.user.ok_or_else(provider_error)?)
            .bearer_auth(access)
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| provider_error())?;
        if provider == "github" {
            #[derive(Deserialize)]
            struct User {
                id: u64,
            }
            let user: User = bounded_json(response).await?;
            user.id.to_string()
        } else {
            #[derive(Deserialize)]
            struct User {
                id: String,
            }
            bounded_json::<User>(response).await?.id
        }
    };
    if subject.is_empty() || subject.len() > 255 {
        return Err(provider_error());
    }
    crate::keys::lock(&mut tx).await?;
    let response = finish_identity(&state, &headers, &mut tx, &flow, &provider, &subject).await?;
    tx.commit().await?;
    Ok(response)
}

async fn finish_identity(
    state: &AuthState,
    headers: &HeaderMap,
    tx: &mut Transaction<'_, Postgres>,
    flow: &Flow,
    provider: &str,
    subject: &str,
) -> ApiResult<Response> {
    let account = attach_identity(tx, flow, provider, subject).await?;
    consume(tx, flow.id).await?;
    let mut response = Redirect::to(&flow.return_to).into_response();
    if matches!(flow.op.as_str(), "link" | "reauth") {
        let sid = flow.session_id.ok_or_else(auth::unauthorized)?;
        sqlx::query("UPDATE sessions SET reauth_at=now(),reauth_method=$2 WHERE id=$1 AND revoked_at IS NULL")
            .bind(sid).bind(provider).execute(&mut **tx).await?;
    } else {
        if flow.op == "claim" {
            crate::legacy::revoke_previous_session(tx, headers).await?;
        } else if let Ok((old_sid, _)) = auth::current_session(state, headers).await {
            auth::revoke(tx, old_sid).await?;
        }
        let (_, refresh, age) =
            auth::create_session(tx, &account, &state.keys.current_kid, Some(provider)).await?;
        response.headers_mut().append(
            header::SET_COOKIE,
            auth::cookie_header(REFRESH_COOKIE, &refresh, age)?,
        );
    }
    response
        .headers_mut()
        .append(header::SET_COOKIE, auth::cookie_header(FLOW_COOKIE, "", 0)?);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    Ok(response)
}

#[cfg(feature = "dev-fake")]
fn allow_dev_fake(state: &AuthState) -> ApiResult<()> {
    let origin = url::Url::parse(&state.public_origin).map_err(|_| auth::unauthorized())?;
    let local = origin
        .host_str()
        .is_some_and(|host| host == "localhost" || host.ends_with(".localhost"));
    if std::env::var("ACCOUNTS_DEV_FAKE").as_deref() != Ok("true") || !local {
        return Err(ApiError(StatusCode::NOT_FOUND, "provider_disabled".into()));
    }
    Ok(())
}

#[cfg(feature = "dev-fake")]
async fn dev_fake_start(
    state: &AuthState,
    headers: &HeaderMap,
    body: &FlowRequest,
) -> ApiResult<Response> {
    allow_dev_fake(state)?;
    let subject = body.dev_subject.as_deref().unwrap_or("local-test-user");
    if subject.is_empty()
        || subject.len() > 64
        || !subject
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return Err(auth::bad("invalid_fake_subject"));
    }
    let (flow, binding) = new_flow(state, headers, &body.op, "dev-fake", &body.return_to).await?;
    sqlx::query("UPDATE auth_flows SET ceremony=$2 WHERE id=$1")
        .bind(flow.id)
        .bind(json!({"subject":subject}))
        .execute(&state.db)
        .await?;
    let mut url = url::Url::parse(&format!(
        "{}/accounts/dev-fake/authorize",
        state.public_origin
    ))
    .map_err(|_| auth::internal())?;
    url.query_pairs_mut()
        .append_pair("state", &flow.id.to_string())
        .append_pair("code_challenge", &pkce_challenge(&flow.pkce_verifier))
        .append_pair("code_challenge_method", "S256");
    let mut response = Json(json!({"id":flow.id,"url":url.as_str()})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        auth::cookie_header(FLOW_COOKIE, &binding, 600)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(feature = "dev-fake")]
#[derive(Deserialize)]
struct FakeAuthorization {
    state: Uuid,
    code_challenge: String,
    code_challenge_method: String,
}

#[cfg(feature = "dev-fake")]
async fn dev_fake_authorize(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Query(query): Query<FakeAuthorization>,
) -> ApiResult<Response> {
    allow_dev_fake(&state)?;
    let mut tx = state.db.begin().await?;
    let flow = lock_flow(&mut tx, &headers, query.state, "dev-fake").await?;
    if query.code_challenge_method != "S256"
        || query.code_challenge != pkce_challenge(&flow.pkce_verifier)
    {
        return Err(auth::unauthorized());
    }
    let code = auth::successor(
        &state.rotate_key,
        &format!("dev-fake:{}", flow.pkce_verifier),
        flow.id,
        0,
    );
    let mut url =
        url::Url::parse(&callback_url(&state, "dev-fake")).map_err(|_| auth::internal())?;
    url.query_pairs_mut()
        .append_pair("state", &flow.id.to_string())
        .append_pair("code", &code);
    Ok(Redirect::to(url.as_str()).into_response())
}

#[cfg(feature = "dev-fake")]
async fn dev_fake_callback(
    state: &AuthState,
    headers: &HeaderMap,
    query: Callback,
) -> ApiResult<Response> {
    allow_dev_fake(state)?;
    if query.error.is_some() {
        return Err(auth::bad("provider_denied"));
    }
    let mut tx = state.db.begin().await?;
    let flow = lock_flow(&mut tx, headers, query.state, "dev-fake").await?;
    check_flow_session(state, headers, &flow).await?;
    validate_return_to(state, &flow.return_to)?;
    let expected = auth::successor(
        &state.rotate_key,
        &format!("dev-fake:{}", flow.pkce_verifier),
        flow.id,
        0,
    );
    let code = query.code.ok_or_else(auth::unauthorized)?;
    if !bool::from(code.as_bytes().ct_eq(expected.as_bytes())) {
        return Err(auth::unauthorized());
    }
    let subject = flow
        .ceremony
        .as_ref()
        .and_then(|value| value.get("subject"))
        .and_then(Value::as_str)
        .unwrap_or("local-test-user");
    crate::keys::lock(&mut tx).await?;
    let response = finish_identity(state, headers, &mut tx, &flow, "dev-fake", subject).await?;
    tx.commit().await?;
    Ok(response)
}

async fn attach_identity(
    tx: &mut Transaction<'_, Postgres>,
    flow: &Flow,
    provider: &str,
    subject: &str,
) -> ApiResult<Account> {
    // Serialize all additions/removals to an account; provider uniqueness also
    // prevents two separate accounts from winning the same external identity.
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT account_id FROM oauth_identities WHERE provider=$1 AND subject=$2",
    )
    .bind(provider)
    .bind(subject)
    .fetch_optional(&mut **tx)
    .await?;
    let id = match flow.op.as_str() {
        "login" => existing.ok_or_else(|| auth::bad("login_not_found"))?,
        "reauth" => {
            if existing != flow.account_id {
                return Err(auth::unauthorized());
            }
            existing.ok_or_else(auth::unauthorized)?
        }
        "signup" => {
            if existing.is_some() {
                return Err(auth::conflict("login_already_registered"));
            }
            let id = Uuid::new_v4();
            let name = format!("Player-{}", &id.simple().to_string()[..12]);
            sqlx::query("INSERT INTO accounts(id,name,kind) VALUES($1,$2,'full')")
                .bind(id)
                .bind(name)
                .execute(&mut **tx)
                .await?;
            id
        }
        "claim" => {
            if existing.is_some() {
                return Err(auth::conflict("login_already_registered"));
            }
            crate::legacy::complete_claim(tx, flow).await?
        }
        "upgrade" | "link" => {
            let id = flow.account_id.ok_or_else(auth::unauthorized)?;
            if existing.is_some_and(|other| other != id) {
                return Err(auth::conflict("login_already_registered"));
            }
            id
        }
        _ => return Err(auth::bad("invalid_operation")),
    };
    let mut account = sqlx::query_as::<_, Account>(
        "SELECT id,name::text,kind,flag FROM accounts WHERE id=$1 AND status='active' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(auth::unauthorized)?;
    if let Some(sid) = flow.session_id {
        auth::lock_session(tx, sid, account.id, flow.op == "link").await?;
    }
    if !matches!(account.kind.as_str(), "full" | "guest")
        || (flow.op == "upgrade" && account.kind != "guest")
        || (flow.op == "link" && account.kind != "full")
    {
        return Err(auth::unauthorized());
    }
    if matches!(flow.op.as_str(), "signup" | "link" | "upgrade" | "claim") {
        let result = sqlx::query(
            "INSERT INTO oauth_identities(provider,subject,account_id) VALUES($1,$2,$3)
            ON CONFLICT(provider,subject) DO NOTHING",
        )
        .bind(provider)
        .bind(subject)
        .bind(id)
        .execute(&mut **tx)
        .await?;
        if result.rows_affected() == 0 {
            let owner: Uuid = sqlx::query_scalar(
                "SELECT account_id FROM oauth_identities WHERE provider=$1 AND subject=$2",
            )
            .bind(provider)
            .bind(subject)
            .fetch_one(&mut **tx)
            .await?;
            if owner != id {
                return Err(auth::conflict("login_already_registered"));
            }
        }
        if flow.op == "upgrade" {
            sqlx::query("UPDATE accounts SET kind='full' WHERE id=$1")
                .bind(id)
                .execute(&mut **tx)
                .await?;
            account.kind = "full".into();
        }
        crate::history::method_activity(tx, id, &flow.op, provider).await?;
    }
    Ok(account)
}

pub async fn bounded_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
) -> ApiResult<T> {
    if !response.status().is_success() {
        return Err(provider_error());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| provider_error())? {
        if bytes.len() + chunk.len() > 65_536 {
            return Err(provider_error());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| provider_error())
}

fn provider_error() -> ApiError {
    ApiError(
        StatusCode::BAD_GATEWAY,
        "provider_verification_failed".into(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GoogleClaims {
    iss: String,
    sub: String,
    aud: Value,
    exp: i64,
    iat: i64,
    nonce: String,
    azp: Option<String>,
}

async fn google_subject(
    state: &AuthState,
    token: &str,
    client_id: &str,
    nonce: &str,
) -> ApiResult<String> {
    let header = jsonwebtoken::decode_header(token).map_err(|_| provider_error())?;
    if header.alg != Algorithm::RS256 {
        return Err(provider_error());
    }
    let kid = header.kid.ok_or_else(provider_error)?;
    let response = state
        .http
        .get("https://www.googleapis.com/oauth2/v3/certs")
        .send()
        .await
        .map_err(|_| provider_error())?;
    let jwks: JwkSet = bounded_json(response).await?;
    let jwk = jwks.find(&kid).ok_or_else(provider_error)?;
    let key = DecodingKey::from_jwk(jwk).map_err(|_| provider_error())?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_audience(&[client_id]);
    validation.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
    validation.leeway = 0;
    validation.set_required_spec_claims(&["iss", "sub", "aud", "exp", "iat"]);
    let claims = jsonwebtoken::decode::<GoogleClaims>(token, &key, &validation)
        .map_err(|_| provider_error())?
        .claims;
    validate_google_claims(&claims, client_id, nonce)?;
    Ok(claims.sub)
}

fn validate_google_claims(claims: &GoogleClaims, client_id: &str, nonce: &str) -> ApiResult<()> {
    let multiple_audiences = claims.aud.as_array().is_some_and(|aud| aud.len() > 1);
    if !bool::from(claims.nonce.as_bytes().ct_eq(nonce.as_bytes()))
        || claims.iat > Utc::now().timestamp() + 30
        || claims.sub.is_empty()
        || claims.sub.len() > 255
        || (multiple_audiences && claims.azp.as_deref() != Some(client_id))
        || claims.azp.as_deref().is_some_and(|azp| azp != client_id)
    {
        return Err(provider_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use sqlx::PgPool;
    #[test]
    fn rfc7636_s256_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
    #[test]
    fn oidc_nonce_and_authorized_party_are_mandatory() {
        let mut claims = GoogleClaims {
            iss: "https://accounts.google.com".into(),
            sub: "123".into(),
            aud: json!(["ours", "other"]),
            exp: Utc::now().timestamp() + 60,
            iat: Utc::now().timestamp(),
            nonce: "nonce".into(),
            azp: None,
        };
        assert!(validate_google_claims(&claims, "ours", "nonce").is_err());
        claims.azp = Some("ours".into());
        assert!(validate_google_claims(&claims, "ours", "nonce").is_ok());
        assert!(validate_google_claims(&claims, "ours", "wrong").is_err());
        claims.azp = Some("other".into());
        assert!(validate_google_claims(&claims, "ours", "nonce").is_err());
    }
    #[tokio::test]
    async fn return_to_stays_on_this_site_and_under_a_known_page() {
        let state =
            auth::tests::state(PgPool::connect_lazy("postgres://unused@localhost/unused").unwrap());
        for path in [
            "/",
            "/?friend=00000000-0000-4000-8000-000000000003",
            "/game/",
            "/game/rooms/ABC?watch=1",
            "/game/%2F%2Fevil.example",
            "/accounts/settings",
            "/accounts/history?game=game",
            "/accounts/manual/claim",
        ] {
            assert!(validate_return_to(&state, path).is_ok(), "{path}");
        }
        for path in [
            "",
            "game/",
            "?x",
            "//evil.example",
            "//evil.example/game/",
            "///evil.example",
            "/\\evil.example",
            "\\\\evil.example",
            "/\t/evil.example",
            " /game/",
            "/game/\n",
            "https://evil.example/game/",
            "https://games.danteb.com",
            "https://games.danteb.com/game/",
            "javascript:alert(1)",
            "/game",
            "/unknown/",
            "/gamex/",
            "/game/../accounts/admin",
            "/game/%2e%2e/accounts/admin",
            "/game/..//evil.example",
            "/game/#token",
            "/accounts/admin",
            "/accounts/recover",
            "/accounts/login",
            "/accounts/v1/me/export",
        ] {
            assert!(validate_return_to(&state, path).is_err(), "{path}");
        }
        let long = format!("/game/{}", "a".repeat(2048));
        assert!(validate_return_to(&state, &long).is_err());
    }
    #[test]
    fn unknown_provider_never_accepts_arbitrary_endpoints() {
        assert!(endpoints("https://evil.example").is_err());
        assert!(endpoints("discord").is_ok());
        assert!(endpoints("github").is_ok());
        assert!(endpoints("google").is_ok());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_flow_binding_one_use_and_guest_upgrade(pool: PgPool) {
        let state = auth::tests::state(pool);
        state.initialize_keys().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let guest = auth::create_guest(&mut tx).await.unwrap();
        let (_, refresh, _) = auth::create_session(&mut tx, &guest, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{REFRESH_COOKIE}={refresh}")).unwrap(),
        );
        assert!(
            new_flow(
                &state,
                &headers,
                "upgrade",
                "github",
                "https://evil.example"
            )
            .await
            .is_err()
        );
        let (flow, binding) = new_flow(&state, &headers, "upgrade", "github", "/game/")
            .await
            .unwrap();
        let mut wrong = headers.clone();
        wrong.insert(
            header::COOKIE,
            HeaderValue::from_static("__Host-acct_flow=wrong-browser"),
        );
        let mut tx = state.db.begin().await.unwrap();
        assert!(lock_flow(&mut tx, &wrong, flow.id, "github").await.is_err());
        tx.rollback().await.unwrap();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!(
                "{REFRESH_COOKIE}={refresh}; {FLOW_COOKIE}={binding}"
            ))
            .unwrap(),
        );
        let mut tx = state.db.begin().await.unwrap();
        let locked = lock_flow(&mut tx, &headers, flow.id, "github")
            .await
            .unwrap();
        check_flow_session(&state, &headers, &locked).await.unwrap();
        let full = attach_identity(&mut tx, &locked, "github", "stable-subject")
            .await
            .unwrap();
        assert_eq!(full.id, guest.id);
        assert_eq!(full.kind, "full");
        consume(&mut tx, flow.id).await.unwrap();
        tx.commit().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        assert!(
            lock_flow(&mut tx, &headers, flow.id, "github")
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();

        let mut tx = state.db.begin().await.unwrap();
        let other = auth::create_guest(&mut tx).await.unwrap();
        let (_, refresh, _) = auth::create_session(&mut tx, &other, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{REFRESH_COOKIE}={refresh}")).unwrap(),
        );
        let (flow, _) = new_flow(&state, &headers, "upgrade", "github", "/game/")
            .await
            .unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let error = attach_identity(&mut tx, &flow, "github", "stable-subject")
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        tx.rollback().await.unwrap();
        let kind: String = sqlx::query_scalar("SELECT kind FROM accounts WHERE id=$1")
            .bind(other.id)
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(kind, "guest");
    }

    #[cfg(feature = "dev-fake")]
    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL, PostgreSQL and ACCOUNTS_DEV_FAKE=true"]
    async fn postgres_local_fake_provider_upgrade_and_replay(pool: PgPool) {
        let mut state = auth::tests::state(pool);
        state.initialize_keys().await.unwrap();
        assert!(allow_dev_fake(&state).is_err());
        state.public_origin = "https://accounts.localhost".into();
        allow_dev_fake(&state).expect("set ACCOUNTS_DEV_FAKE=true for this local-only test");
        let mut tx = state.db.begin().await.unwrap();
        let guest = auth::create_guest(&mut tx).await.unwrap();
        let (_, refresh, _) = auth::create_session(&mut tx, &guest, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{REFRESH_COOKIE}={refresh}")).unwrap(),
        );
        let started = dev_fake_start(
            &state,
            &headers,
            &FlowRequest {
                op: "upgrade".into(),
                provider: "dev-fake".into(),
                return_to: "/game/".into(),
                dev_subject: Some("smoke-one".into()),
            },
        )
        .await
        .unwrap();
        let binding = started.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = axum::body::to_bytes(started.into_body(), 65536)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let id = Uuid::parse_str(body["id"].as_str().unwrap()).unwrap();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{REFRESH_COOKIE}={refresh}; {binding}")).unwrap(),
        );
        let mut tx = state.db.begin().await.unwrap();
        let flow = lock_flow(&mut tx, &headers, id, "dev-fake").await.unwrap();
        tx.rollback().await.unwrap();
        let authorization = dev_fake_authorize(
            State(state.clone()),
            headers.clone(),
            Query(FakeAuthorization {
                state: flow.id,
                code_challenge: pkce_challenge(&flow.pkce_verifier),
                code_challenge_method: "S256".into(),
            }),
        )
        .await
        .unwrap();
        let redirect =
            url::Url::parse(authorization.headers()[header::LOCATION].to_str().unwrap()).unwrap();
        let code = redirect
            .query_pairs()
            .find(|(name, _)| name == "code")
            .unwrap()
            .1
            .into_owned();
        assert!(
            dev_fake_callback(
                &state,
                &headers,
                Callback {
                    state: flow.id,
                    code: Some("wrong".into()),
                    error: None
                }
            )
            .await
            .is_err()
        );
        let response = dev_fake_callback(
            &state,
            &headers,
            Callback {
                state: flow.id,
                code: Some(code.clone()),
                error: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(response.headers()[header::LOCATION], "/game/");
        let kind: String = sqlx::query_scalar("SELECT kind FROM accounts WHERE id=$1")
            .bind(guest.id)
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(kind, "full");
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM oauth_identities WHERE account_id=$1")
                .bind(guest.id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(subject, "smoke-one");
        assert!(
            dev_fake_callback(
                &state,
                &headers,
                Callback {
                    state: flow.id,
                    code: Some(code),
                    error: None
                }
            )
            .await
            .is_err()
        );
    }
}
