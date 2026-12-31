//! Resident, user-verifying passkeys; all ceremony state stays in PostgreSQL.
//! Nickname edits use PATCH with a JSON label and require recent reauthentication.
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use webauthn_rs::prelude::*;

use crate::{
    auth::{self, Account, AuthState, FLOW_COOKIE, REFRESH_COOKIE},
    error::{ApiError, ApiResult},
    oauth,
};

pub fn router() -> Router<AuthState> {
    Router::new()
        .route("/v1/auth/passkeys/register/start", post(register_start))
        .route("/v1/auth/passkeys/register/finish", post(register_finish))
        .route(
            "/v1/auth/passkeys/authenticate/start",
            post(authenticate_start),
        )
        .route(
            "/v1/auth/passkeys/authenticate/finish",
            post(authenticate_finish),
        )
        .route(
            "/v1/auth/passkeys/{credential_id}",
            delete(remove).patch(rename),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    op: String,
    return_to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Finish {
    id: Uuid,
    credential: Value,
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    label: String,
}

fn validate_label(label: &str) -> ApiResult<String> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 80 || label.chars().any(char::is_control) {
        return Err(auth::bad("invalid_label"));
    }
    Ok(trimmed.to_owned())
}

#[derive(Serialize, Deserialize)]
struct Registration {
    state: PasskeyRegistration,
    user_id: Uuid,
    name: String,
    /// The hash of the recovery link this uses up.
    #[serde(default)]
    recovery: Option<Vec<u8>>,
}

fn failed() -> ApiError {
    auth::bad("invalid_passkey")
}

fn start_response(id: Uuid, options: Value, binding: &str) -> ApiResult<Response> {
    let public_key = options
        .get("publicKey")
        .cloned()
        .ok_or_else(auth::internal)?;
    let mut response = Json(json!({"id":id,"publicKey":public_key})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        auth::cookie_header(FLOW_COOKIE, binding, 600)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

async fn register_start(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<Start>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    if !matches!(body.op.as_str(), "signup" | "upgrade" | "link" | "claim") {
        return Err(auth::bad("invalid_operation"));
    }
    let (flow, binding) = oauth::new_flow(
        &state,
        &headers,
        &body.op,
        "passkey-register",
        &body.return_to,
    )
    .await?;
    let (user_id, name) = if let Some(id) = flow.account_id {
        let name: String = sqlx::query_scalar("SELECT name::text FROM accounts WHERE id=$1")
            .bind(id)
            .fetch_one(&state.db)
            .await?;
        (id, name)
    } else {
        let id = Uuid::new_v4();
        (id, format!("Player-{}", &id.simple().to_string()[..12]))
    };
    begin_registration(&state, flow, &binding, user_id, name, None).await
}

pub async fn begin_registration(
    state: &AuthState,
    flow: oauth::Flow,
    binding: &str,
    user_id: Uuid,
    name: String,
    recovery: Option<Vec<u8>>,
) -> ApiResult<Response> {
    let stored: Vec<Value> =
        sqlx::query_scalar("SELECT passkey FROM passkeys WHERE account_id=$1 AND rp_id=$2")
            .bind(user_id)
            .bind(&state.rp_id)
            .fetch_all(&state.db)
            .await?;
    let exclude = stored
        .into_iter()
        .map(serde_json::from_value::<Passkey>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| auth::internal())?
        .iter()
        .map(|key| key.cred_id().clone())
        .collect::<Vec<_>>();
    let (options, registration) = state
        .webauthn
        .start_passkey_registration(user_id, &name, &name, Some(exclude))
        .map_err(|_| failed())?;
    let mut options = serde_json::to_value(options).map_err(|_| auth::internal())?;
    require_resident_options(&mut options)?;
    let ceremony = Registration {
        state: registration,
        user_id,
        name,
        recovery,
    };
    sqlx::query("UPDATE auth_flows SET ceremony=$2 WHERE id=$1")
        .bind(flow.id)
        .bind(serde_json::to_value(ceremony).map_err(|_| auth::internal())?)
        .execute(&state.db)
        .await?;
    start_response(flow.id, options, binding)
}

fn require_resident_options(options: &mut Value) -> ApiResult<()> {
    // webauthn-rs's Passkey registration intentionally defaults to non-resident.
    // Keep its UV-required verification state, but require discoverability in
    // the browser options; login also requires a verified resident user handle.
    let selection = options
        .pointer_mut("/publicKey/authenticatorSelection")
        .and_then(Value::as_object_mut)
        .ok_or_else(auth::internal)?;
    selection.insert("residentKey".into(), json!("required"));
    selection.insert("requireResidentKey".into(), json!(true));
    selection.insert("userVerification".into(), json!("required"));
    Ok(())
}

async fn register_finish(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<Finish>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    let label = validate_label(body.label.as_deref().unwrap_or("Passkey"))?;
    let credential: RegisterPublicKeyCredential =
        serde_json::from_value(body.credential).map_err(|_| failed())?;
    let mut tx = state.db.begin().await?;
    let flow = oauth::lock_flow(&mut tx, &headers, body.id, "passkey-register").await?;
    oauth::check_flow_session(&state, &headers, &flow).await?;
    let registration: Registration =
        serde_json::from_value(flow.ceremony.clone().ok_or_else(failed)?).map_err(|_| failed())?;
    let passkey = state
        .webauthn
        .finish_passkey_registration(&credential, &registration.state)
        .map_err(|_| failed())?;
    crate::keys::lock(&mut tx).await?;
    let user_id = registration.user_id;
    if flow.op == "claim" && crate::legacy::complete_claim(&mut tx, &flow).await? != user_id {
        return Err(auth::unauthorized());
    }
    if flow.op == "recover" {
        let link = registration.recovery.ok_or_else(auth::unauthorized)?;
        crate::recovery::consume(&mut tx, user_id, &link).await?;
    }
    if flow.op == "signup" {
        sqlx::query("INSERT INTO accounts(id,name,kind) VALUES($1,$2,'full')")
            .bind(user_id)
            .bind(&registration.name)
            .execute(&mut *tx)
            .await?;
    } else if flow.account_id != Some(user_id) {
        return Err(auth::unauthorized());
    }
    let mut account = sqlx::query_as::<_, Account>(
        "SELECT id,name::text,kind,flag FROM accounts WHERE id=$1 AND status='active' FOR UPDATE",
    )
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(auth::unauthorized)?;
    if let Some(sid) = flow.session_id {
        auth::lock_session(&mut tx, sid, account.id, flow.op == "link").await?;
    }
    if (flow.op == "upgrade" && account.kind != "guest")
        || (matches!(flow.op.as_str(), "link" | "recover") && account.kind != "full")
        || !matches!(
            flow.op.as_str(),
            "signup" | "link" | "upgrade" | "claim" | "recover"
        )
    {
        return Err(auth::unauthorized());
    }
    let inserted = sqlx::query(
        "INSERT INTO passkeys(cred_id,account_id,passkey,label,rp_id) VALUES($1,$2,$3,$4,$5)
        ON CONFLICT(cred_id) DO NOTHING",
    )
    .bind(passkey.cred_id().as_slice())
    .bind(user_id)
    .bind(serde_json::to_value(&passkey).map_err(|_| auth::internal())?)
    .bind(label)
    .bind(&state.rp_id)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(auth::conflict("credential_already_registered"));
    }
    if flow.op == "upgrade" {
        sqlx::query("UPDATE accounts SET kind='full' WHERE id=$1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        account.kind = "full".into();
    }
    crate::history::method_activity(&mut tx, user_id, &flow.op, "passkey").await?;
    oauth::consume(&mut tx, flow.id).await?;
    let mut response =
        Json(json!({"ok":true,"return_to":flow.return_to,"account":account})).into_response();
    if flow.op != "link" {
        if flow.op == "recover" {
            crate::admin::revoke_all(&mut tx, user_id).await?;
        }
        if flow.op == "claim" {
            crate::legacy::revoke_previous_session(&mut tx, &headers).await?;
        } else if let Ok((old_sid, _)) = auth::current_session(&state, &headers).await {
            auth::revoke(&mut tx, old_sid).await?;
        }
        let (_, refresh, age) =
            auth::create_session(&mut tx, &account, &state.keys.current_kid, Some("passkey"))
                .await?;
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
    tx.commit().await?;
    Ok(response)
}

async fn authenticate_start(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<Start>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    if !matches!(body.op.as_str(), "login" | "reauth") {
        return Err(auth::bad("invalid_operation"));
    }
    let (flow, binding) = oauth::new_flow(
        &state,
        &headers,
        &body.op,
        "passkey-authenticate",
        &body.return_to,
    )
    .await?;
    let (options, authentication) = state
        .webauthn
        .start_discoverable_authentication()
        .map_err(|_| failed())?;
    sqlx::query("UPDATE auth_flows SET ceremony=$2 WHERE id=$1")
        .bind(flow.id)
        .bind(serde_json::to_value(authentication).map_err(|_| auth::internal())?)
        .execute(&state.db)
        .await?;
    // Conditional mediation is optional UI, not part of the proof. A normal
    // explicit login dialog works with the same discoverable challenge.
    start_response(
        flow.id,
        serde_json::to_value(options).map_err(|_| auth::internal())?,
        &binding,
    )
}

async fn authenticate_finish(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<Finish>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    let credential: PublicKeyCredential =
        serde_json::from_value(body.credential).map_err(|_| failed())?;
    let mut tx = state.db.begin().await?;
    let flow = oauth::lock_flow(&mut tx, &headers, body.id, "passkey-authenticate").await?;
    oauth::check_flow_session(&state, &headers, &flow).await?;
    let authentication: DiscoverableAuthentication =
        serde_json::from_value(flow.ceremony.clone().ok_or_else(failed)?).map_err(|_| failed())?;
    let (user_id, cred_id) = state
        .webauthn
        .identify_discoverable_authentication(&credential)
        .map_err(|_| failed())?;
    if flow.op == "reauth" && flow.account_id != Some(user_id) {
        return Err(auth::unauthorized());
    }
    crate::keys::lock(&mut tx).await?;
    let account = sqlx::query_as::<_, Account>(
        "SELECT id,name::text,kind,flag FROM accounts WHERE id=$1 AND status='active' AND kind='full' FOR UPDATE")
        .bind(user_id).fetch_optional(&mut *tx).await?.ok_or_else(auth::unauthorized)?;
    let row = sqlx::query(
        "SELECT passkey FROM passkeys WHERE cred_id=$1 AND account_id=$2 AND rp_id=$3 FOR UPDATE",
    )
    .bind(cred_id)
    .bind(user_id)
    .bind(&state.rp_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(auth::unauthorized)?;
    if let Some(sid) = flow.session_id {
        auth::lock_session(&mut tx, sid, account.id, false).await?;
    }
    let mut passkey: Passkey =
        serde_json::from_value(row.get("passkey")).map_err(|_| auth::internal())?;
    let discoverable = DiscoverableKey::from(passkey.clone());
    let result = state
        .webauthn
        .finish_discoverable_authentication(&credential, authentication, &[discoverable])
        .map_err(|_| failed())?;
    if !result.user_verified() {
        return Err(failed());
    }
    passkey.update_credential(&result).ok_or_else(failed)?;
    sqlx::query("UPDATE passkeys SET passkey=$2,last_used_at=now() WHERE cred_id=$1")
        .bind(cred_id)
        .bind(serde_json::to_value(passkey).map_err(|_| auth::internal())?)
        .execute(&mut *tx)
        .await?;
    oauth::consume(&mut tx, flow.id).await?;
    let mut response =
        Json(json!({"ok":true,"return_to":flow.return_to,"account":account})).into_response();
    if flow.op == "reauth" {
        sqlx::query("UPDATE sessions SET reauth_at=now(),reauth_method='passkey' WHERE id=$1 AND revoked_at IS NULL")
            .bind(flow.session_id.ok_or_else(auth::unauthorized)?).execute(&mut *tx).await?;
    } else {
        if let Ok((sid, _)) = auth::current_session(&state, &headers).await {
            auth::revoke(&mut tx, sid).await?;
        }
        let (_, refresh, age) =
            auth::create_session(&mut tx, &account, &state.keys.current_kid, Some("passkey"))
                .await?;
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
    tx.commit().await?;
    Ok(response)
}

async fn rename(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(credential_id): Path<String>,
    Json(body): Json<Rename>,
) -> ApiResult<StatusCode> {
    auth::class_a(&state, &headers)?;
    let (sid, account) = auth::current_session(&state, &headers).await?;
    auth::require_reauth(&state, sid, false).await?;
    let label = validate_label(&body.label)?;
    let cred_id = URL_SAFE_NO_PAD
        .decode(credential_id)
        .map_err(|_| auth::bad("invalid_credential_id"))?;
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
        .bind(account.id)
        .execute(&mut *tx)
        .await?;
    auth::lock_session(&mut tx, sid, account.id, true).await?;
    let updated =
        sqlx::query("UPDATE passkeys SET label=$3 WHERE cred_id=$1 AND account_id=$2 AND rp_id=$4")
            .bind(cred_id)
            .bind(account.id)
            .bind(label)
            .bind(&state.rp_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if updated == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "method_not_found".into()));
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path(credential_id): Path<String>,
    Json(_): Json<Value>,
) -> ApiResult<StatusCode> {
    auth::class_a(&state, &headers)?;
    let (sid, account) = auth::current_session(&state, &headers).await?;
    auth::require_reauth(&state, sid, false).await?;
    let cred_id = URL_SAFE_NO_PAD
        .decode(credential_id)
        .map_err(|_| auth::bad("invalid_credential_id"))?;
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
        .bind(account.id)
        .execute(&mut *tx)
        .await?;
    auth::lock_session(&mut tx, sid, account.id, true).await?;
    if account.kind != "full" || auth::login_methods(&state, &mut tx, account.id).await? <= 1 {
        return Err(auth::conflict("last_login_method"));
    }
    let deleted =
        sqlx::query("DELETE FROM passkeys WHERE cred_id=$1 AND account_id=$2 AND rp_id=$3")
            .bind(cred_id)
            .bind(account.id)
            .bind(&state.rp_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
    if deleted == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "method_not_found".into()));
    }
    crate::history::activity(
        &mut tx,
        account.id,
        "sign_in_method_removed",
        None,
        None,
        json!({"method":"passkey"}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nickname_validation_trims_and_limits_unicode_characters() {
        assert_eq!(validate_label("  Work laptop  ").unwrap(), "Work laptop");
        assert!(validate_label(&"é".repeat(80)).is_ok());
        for label in [
            "".into(),
            "   ".into(),
            "a\nb".into(),
            "\tLaptop".into(),
            "é".repeat(81),
        ] {
            assert_eq!(validate_label(&label).unwrap_err().1, "invalid_label");
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn nickname_management_and_metadata_are_private_and_reauthenticated(db: sqlx::PgPool) {
        use axum::{body::Body, http::Request};
        use chrono::{DateTime, Utc};
        use http_body_util::BodyExt;
        use tower::ServiceExt;

        async fn request(
            state: &AuthState,
            method: &str,
            path: &str,
            cookie: &str,
            origin: &str,
            body: Value,
        ) -> Response {
            auth::router(state.clone())
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::COOKIE, cookie)
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        let state = auth::tests::state(db);
        let mut tx = state.db.begin().await.unwrap();
        let owner = auth::create_guest(&mut tx).await.unwrap();
        let other = auth::create_guest(&mut tx).await.unwrap();
        sqlx::query("UPDATE accounts SET kind='full' WHERE id IN ($1,$2)")
            .bind(owner.id)
            .bind(other.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        let (sid, refresh, _) = auth::create_session(&mut tx, &owner, "current", Some("passkey"))
            .await
            .unwrap();
        for (id, account) in [
            (b"own".as_slice(), owner.id),
            (b"other".as_slice(), other.id),
        ] {
            sqlx::query(
                "INSERT INTO passkeys(cred_id,account_id,passkey,rp_id) VALUES($1,$2,'{}',$3)",
            )
            .bind(id)
            .bind(account)
            .bind(&state.rp_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let cookie = format!("{REFRESH_COOKIE}={refresh}");
        let path = format!("/v1/auth/passkeys/{}", URL_SAFE_NO_PAD.encode(b"own"));
        let other_path = format!("/v1/auth/passkeys/{}", URL_SAFE_NO_PAD.encode(b"other"));
        let label = json!({"label":"  Work laptop  "});
        for (target, cookies, origin, body, expected) in [
            (
                path.as_str(),
                cookie.as_str(),
                state.public_origin.as_str(),
                label.clone(),
                StatusCode::NO_CONTENT,
            ),
            (
                other_path.as_str(),
                cookie.as_str(),
                state.public_origin.as_str(),
                label.clone(),
                StatusCode::NOT_FOUND,
            ),
            (
                path.as_str(),
                "",
                state.public_origin.as_str(),
                label.clone(),
                StatusCode::UNAUTHORIZED,
            ),
            (
                path.as_str(),
                cookie.as_str(),
                "https://evil.example",
                label.clone(),
                StatusCode::FORBIDDEN,
            ),
            (
                path.as_str(),
                cookie.as_str(),
                state.public_origin.as_str(),
                json!({"label":"  "}),
                StatusCode::BAD_REQUEST,
            ),
            (
                "/v1/auth/passkeys/!",
                cookie.as_str(),
                state.public_origin.as_str(),
                label.clone(),
                StatusCode::BAD_REQUEST,
            ),
        ] {
            assert_eq!(
                request(&state, "PATCH", target, cookies, origin, body)
                    .await
                    .status(),
                expected
            );
        }
        let response = request(
            &state,
            "POST",
            "/v1/auth/methods/list",
            &cookie,
            &state.public_origin,
            json!({}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let listed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(listed["passkeys"].as_array().unwrap().len(), 1);
        let key = &listed["passkeys"][0];
        assert_eq!(key["label"], "Work laptop");
        assert_eq!(key["id"], URL_SAFE_NO_PAD.encode(b"own"));
        assert!(DateTime::parse_from_rfc3339(key["created_at"].as_str().unwrap()).is_ok());
        assert!(key["last_used_at"].is_null());
        assert!(key.get("passkey").is_none());
        assert_eq!(listed["methods"], listed["passkeys"]);
        let created_at = key["created_at"].clone();
        sqlx::query("UPDATE passkeys SET last_used_at=now() WHERE cred_id=$1")
            .bind(b"own".as_slice())
            .execute(&state.db)
            .await
            .unwrap();
        let response = request(
            &state,
            "POST",
            "/v1/auth/methods/list",
            &cookie,
            &state.public_origin,
            json!({}),
        )
        .await;
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let listed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(listed["passkeys"][0]["created_at"], created_at);
        assert!(
            DateTime::parse_from_rfc3339(listed["passkeys"][0]["last_used_at"].as_str().unwrap())
                .is_ok()
        );
        let stored: (String, DateTime<Utc>, Option<DateTime<Utc>>) =
            sqlx::query_as("SELECT label,created_at,last_used_at FROM passkeys WHERE cred_id=$1")
                .bind(b"other".as_slice())
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(stored.0, "Passkey");
        assert!(stored.2.is_none());

        sqlx::query("UPDATE sessions SET reauth_at=now()-interval '6 minutes' WHERE id=$1")
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        let response = request(
            &state,
            "PATCH",
            &path,
            &cookie,
            &state.public_origin,
            json!({"label":"Must not persist"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
            "reauth_required"
        );
        sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1")
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(
            request(&state, "PATCH", &path, &cookie, &state.public_origin, label)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let label: String = sqlx::query_scalar("SELECT label FROM passkeys WHERE cred_id=$1")
            .bind(b"own".as_slice())
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(label, "Work laptop");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn passkeys_only_guest_upgrade_and_cookie_free_device_login(db: sqlx::PgPool) {
        use http_body_util::BodyExt;
        use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
        async fn read(response: Response) -> (String, Value) {
            let cookies = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .map(|value| value.to_str().unwrap().split(';').next().unwrap())
                .collect::<Vec<_>>()
                .join("; ");
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (cookies, serde_json::from_slice(&bytes).unwrap())
        }
        fn headers(state: &AuthState, cookies: &str) -> HeaderMap {
            HeaderMap::from_iter([
                (header::ORIGIN, state.public_origin.parse().unwrap()),
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                ),
                (header::COOKIE, cookies.parse().unwrap()),
            ])
        }
        let state = auth::tests::state(db);
        assert!(state.oauth.is_empty());
        state.initialize_keys().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let guest = auth::create_guest(&mut tx).await.unwrap();
        let (sid, refresh, _) = auth::create_session(&mut tx, &guest, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let cookie = format!("{}={refresh}", auth::REFRESH_COOKIE);
        let response = register_start(
            State(state.clone()),
            headers(&state, &cookie),
            Json(Start {
                op: "upgrade".into(),
                return_to: "/".into(),
            }),
        )
        .await
        .unwrap();
        let (binding, start) = read(response).await;
        assert_eq!(
            start["publicKey"]["authenticatorSelection"]["residentKey"],
            "required"
        );
        assert_eq!(
            start["publicKey"]["authenticatorSelection"]["userVerification"],
            "required"
        );
        let mut options = json!({"publicKey":start["publicKey"]});
        // The UV-capable software token has no resident storage. Only the test
        // driver relaxes storage selection, then supplies the resident handle.
        options["publicKey"]["authenticatorSelection"]["residentKey"] = json!("discouraged");
        options["publicKey"]["authenticatorSelection"]["requireResidentKey"] = json!(false);
        let mut authenticator = WebauthnAuthenticator::new(SoftPasskey::new(true));
        let credential = authenticator
            .do_registration(
                Url::parse(&state.public_origin).unwrap(),
                serde_json::from_value(options).unwrap(),
            )
            .unwrap();
        let credential = serde_json::to_value(credential).unwrap();
        let response = register_finish(
            State(state.clone()),
            headers(&state, &format!("{cookie}; {binding}")),
            Json(Finish {
                id: serde_json::from_value(start["id"].clone()).unwrap(),
                credential: credential.clone(),
                label: Some("My passkey".into()),
            }),
        )
        .await
        .unwrap();
        let (_, upgraded) = read(response).await;
        assert_eq!(upgraded["account"]["id"], json!(guest.id));
        assert_eq!(upgraded["account"]["kind"], "full");
        let created_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
            "SELECT created_at FROM passkeys WHERE account_id=$1 AND last_used_at IS NULL",
        )
        .bind(guest.id)
        .fetch_one(&state.db)
        .await
        .unwrap();
        let revoked: bool =
            sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM sessions WHERE id=$1")
                .bind(sid)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert!(revoked);
        // A different device/session has none of the guest's cookies.
        let response = authenticate_start(
            State(state.clone()),
            headers(&state, ""),
            Json(Start {
                op: "login".into(),
                return_to: "/".into(),
            }),
        )
        .await
        .unwrap();
        let (binding, start) = read(response).await;
        assert!(
            start["publicKey"]
                .get("allowCredentials")
                .is_none_or(|value| value.as_array().unwrap().is_empty())
        );
        let mut options = json!({"publicKey":start["publicKey"]});
        options["publicKey"]["allowCredentials"] =
            json!([{"id":credential["id"],"type":"public-key"}]);
        let assertion = authenticator
            .do_authentication(
                Url::parse(&state.public_origin).unwrap(),
                serde_json::from_value(options).unwrap(),
            )
            .unwrap();
        let mut assertion = serde_json::to_value(assertion).unwrap();
        assertion["response"]["userHandle"] = json!(URL_SAFE_NO_PAD.encode(guest.id.as_bytes()));
        let mut invalid_assertion = assertion.clone();
        invalid_assertion["response"]["signature"] = json!(URL_SAFE_NO_PAD.encode([0; 64]));
        assert!(
            authenticate_finish(
                State(state.clone()),
                headers(&state, &binding),
                Json(Finish {
                    id: serde_json::from_value(start["id"].clone()).unwrap(),
                    credential: invalid_assertion,
                    label: None,
                }),
            )
            .await
            .is_err()
        );
        let unused: bool =
            sqlx::query_scalar("SELECT last_used_at IS NULL FROM passkeys WHERE account_id=$1")
                .bind(guest.id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert!(unused);
        let response = authenticate_finish(
            State(state.clone()),
            headers(&state, &binding),
            Json(Finish {
                id: serde_json::from_value(start["id"].clone()).unwrap(),
                credential: assertion,
                label: None,
            }),
        )
        .await
        .unwrap();
        let (cookies, signed_in) = read(response).await;
        assert!(cookies.contains(auth::REFRESH_COOKIE));
        assert_eq!(signed_in["account"]["id"], json!(guest.id));
        assert_eq!(signed_in["account"]["kind"], "full");
        let metadata: (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("SELECT created_at,last_used_at FROM passkeys WHERE account_id=$1")
                .bind(guest.id)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(metadata.0, created_at);
        assert!(metadata.1 >= created_at);
    }

    #[test]
    fn registration_requires_resident_key_and_uv() {
        let origin = Url::parse("https://games.danteb.com").unwrap();
        let webauthn = WebauthnBuilder::new("games.danteb.com", &origin)
            .unwrap()
            .build()
            .unwrap();
        let (options, _) = webauthn
            .start_passkey_registration(Uuid::new_v4(), "tester", "tester", None)
            .unwrap();
        let mut options = serde_json::to_value(options).unwrap();
        require_resident_options(&mut options).unwrap();
        assert_eq!(
            options.pointer("/publicKey/authenticatorSelection/residentKey"),
            Some(&json!("required"))
        );
        assert_eq!(
            options.pointer("/publicKey/authenticatorSelection/requireResidentKey"),
            Some(&json!(true))
        );
        assert_eq!(
            options.pointer("/publicKey/authenticatorSelection/userVerification"),
            Some(&json!("required"))
        );
    }
    #[test]
    fn discoverable_login_has_no_account_selected_by_caller() {
        let origin = Url::parse("https://games.danteb.com").unwrap();
        let webauthn = WebauthnBuilder::new("games.danteb.com", &origin)
            .unwrap()
            .build()
            .unwrap();
        let (challenge, _) = webauthn.start_discoverable_authentication().unwrap();
        let options = serde_json::to_value(challenge).unwrap();
        assert_eq!(
            options.pointer("/publicKey/userVerification"),
            Some(&json!("required"))
        );
        assert!(
            options
                .pointer("/publicKey/allowCredentials")
                .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
        );
    }
}
