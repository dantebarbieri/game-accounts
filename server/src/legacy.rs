//! One-time Skyjo import and password-first credential claims.
use std::{collections::HashSet, net::SocketAddr, sync::LazyLock};

use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordVerifier},
};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::Sha256;
use sqlx::{PgPool, Postgres, Row, Transaction};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{self, AuthState, FLOW_COOKIE},
    error::{ApiError, ApiResult},
    oauth::{self, Flow},
};

static VERIFY_SLOTS: Semaphore = Semaphore::const_new(4);
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    use argon2::password_hash::{PasswordHasher, SaltString};
    Argon2::default()
        .hash_password(
            b"not-a-legacy-password",
            &SaltString::encode_b64(b"legacy-dummy-salt").expect("fixed salt"),
        )
        .expect("fixed Argon2 configuration")
        .to_string()
});

#[derive(Deserialize, sqlx::FromRow)]
#[serde(deny_unknown_fields)]
pub struct LegacyUser {
    pub id: Uuid,
    pub username: String,
    pub password_hash: String,
}

#[derive(Serialize)]
pub struct ImportSummary {
    pub imported: usize,
    pub existing: usize,
}

fn valid_hash(hash: &str) -> bool {
    if hash.len() > 512 {
        return false;
    }
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    let bounded = matches!(
        parsed.algorithm.as_str(),
        "argon2id" | "argon2i" | "argon2d"
    ) && matches!(parsed.version, Some(16 | 19))
        && parsed.salt.is_some()
        && parsed.hash.is_some_and(|h| (16..=64).contains(&h.len()))
        && parsed
            .params
            .get_decimal("m")
            .is_some_and(|v| (8..=65536).contains(&v))
        && parsed
            .params
            .get_decimal("t")
            .is_some_and(|v| (1..=10).contains(&v))
        && parsed
            .params
            .get_decimal("p")
            .is_some_and(|v| (1..=8).contains(&v))
        && parsed.params.iter().count() == 3;
    bounded
        && parsed.salt.is_some_and(|salt| {
            let mut decoded = [0; 64];
            salt.decode_b64(&mut decoded)
                .is_ok_and(|bytes| bytes.len() >= 8)
        })
        && argon2::Params::new(
            parsed.params.get_decimal("m").unwrap_or(0),
            parsed.params.get_decimal("t").unwrap_or(0),
            parsed.params.get_decimal("p").unwrap_or(0),
            parsed.hash.map(|hash| hash.len()),
        )
        .is_ok()
}

/// Never updates an existing mapping or restores a claimed/purged password hash.
pub async fn import_skyjo(db: &PgPool, users: Vec<LegacyUser>) -> anyhow::Result<ImportSummary> {
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for user in &users {
        anyhow::ensure!(
            !user.username.is_empty()
                && user.username.len() <= 256
                && !user.username.chars().any(char::is_control)
                && valid_hash(&user.password_hash),
            "invalid Skyjo legacy username or Argon2 PHC hash for user {}",
            user.id
        );
        anyhow::ensure!(
            ids.insert(user.id) && names.insert(&user.username),
            "duplicate legacy user ID or exact username in import"
        );
    }
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('skyjo-legacy-import',0))")
        .execute(&mut *tx)
        .await?;
    let mut summary = ImportSummary {
        imported: 0,
        existing: 0,
    };
    for user in users {
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT legacy_username FROM skyjo_legacy_users WHERE legacy_user_id=$1",
        )
        .bind(user.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(name) = existing {
            anyhow::ensure!(
                name == user.username,
                "legacy user {} changed username",
                user.id
            );
            summary.existing += 1;
            continue;
        }
        sqlx::query(
            "INSERT INTO skyjo_legacy_import(singleton) VALUES(true) ON CONFLICT DO NOTHING",
        )
        .execute(&mut *tx)
        .await?;
        let open: bool =
            sqlx::query_scalar("SELECT closes_at>now() FROM skyjo_legacy_import WHERE singleton")
                .fetch_one(&mut *tx)
                .await?;
        anyhow::ensure!(
            open,
            "Skyjo's 90-day claim window is closed; new imports are disabled"
        );
        let account = Uuid::new_v4();
        let mut candidate = user.username.clone();
        let mut needs_rename = !crate::social::valid_name(&candidate);
        loop {
            if needs_rename {
                let n: i64 = sqlx::query_scalar("SELECT nextval('skyjo_legacy_names')")
                    .fetch_one(&mut *tx)
                    .await?;
                candidate = format!("skyjo-{n}");
            }
            let inserted: Option<Uuid> = sqlx::query_scalar(
                "INSERT INTO accounts(id,kind,name)
                 SELECT $1,'legacy_unclaimed',$2
                 WHERE NOT EXISTS(SELECT 1 FROM held_names WHERE name=$2 AND until_at>now())
                 ON CONFLICT(name) DO NOTHING RETURNING id",
            )
            .bind(account)
            .bind(&candidate)
            .fetch_optional(&mut *tx)
            .await?;
            if inserted.is_some() {
                break;
            }
            needs_rename = true;
        }
        sqlx::query(
            "INSERT INTO skyjo_legacy_users(legacy_user_id,account_id,legacy_username,password_hash,needs_rename)
             VALUES($1,$2,$3,$4,$5)",
        ).bind(user.id).bind(account).bind(user.username).bind(user.password_hash)
            .bind(needs_rename).execute(&mut *tx).await?;
        summary.imported += 1;
    }
    crate::admin::audit(
        &mut tx,
        None,
        "skyjo_legacy_import",
        "skyjo",
        json!(summary),
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error:?}"))?;
    tx.commit().await?;
    Ok(summary)
}

pub fn router() -> Router<AuthState> {
    Router::new().route("/v1/auth/claim/skyjo", post(begin))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRequest {
    username: String,
    password: String,
    name: Option<String>,
    return_to: Option<String>,
}

fn denied() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "legacy_claim_denied".into())
}
fn limited() -> ApiError {
    ApiError(
        StatusCode::TOO_MANY_REQUESTS,
        "legacy_claim_throttled".into(),
    )
}

pub fn subject(state: &AuthState, scope: &str, value: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&state.rotate_key).expect("HMAC key");
    mac.update(scope.as_bytes());
    mac.update(&[0]);
    mac.update(value.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

pub async fn count_attempt(
    tx: &mut Transaction<'_, Postgres>,
    bucket: &str,
    subject: &[u8],
    seconds: i32,
    maximum: i32,
) -> ApiResult<bool> {
    let count: Option<i32> = sqlx::query_scalar(
        "INSERT INTO rate_limits(bucket,subject,window_at,count)
         VALUES($1,$2,to_timestamp(floor(extract(epoch FROM now())/$3)*$3),1)
         ON CONFLICT(bucket,subject,window_at) DO UPDATE SET count=rate_limits.count+1
         WHERE rate_limits.count<$4 RETURNING count",
    )
    .bind(bucket)
    .bind(subject)
    .bind(seconds as f64)
    .bind(maximum)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(count.is_some())
}

async fn begin(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<ClaimRequest>,
) -> ApiResult<Response> {
    auth::class_a(&state, &headers)?;
    let return_to = body.return_to.as_deref().unwrap_or("/");
    oauth::validate_return_to(&state, return_to)?;
    if body.username.is_empty()
        || body.username.len() > 256
        || body.password.len() > 1024
        || body
            .name
            .as_ref()
            .is_some_and(|name| !crate::social::valid_name(name))
    {
        return Err(auth::bad("invalid_claim"));
    }
    let ip = auth::client_ip(&state, peer, &headers)?;
    let mut tx = state.db.begin().await?;
    let ip_allowed = count_attempt(
        &mut tx,
        "skyjo-claim-ip",
        &subject(&state, "legacy-ip", &ip.to_string()),
        3600,
        20,
    )
    .await?;
    let user_allowed = count_attempt(
        &mut tx,
        "skyjo-claim-user",
        &subject(&state, "legacy-user", &body.username),
        900,
        5,
    )
    .await?;
    if !ip_allowed || !user_allowed {
        tx.commit().await?;
        return Err(limited());
    }
    let row = sqlx::query(
        "SELECT l.legacy_user_id,l.account_id,l.password_hash,l.needs_rename,l.failed_attempts,l.locked_until
         FROM skyjo_legacy_users l JOIN accounts a ON a.id=l.account_id
         WHERE l.legacy_username=$1 AND l.claimed_at IS NULL AND a.kind='legacy_unclaimed'
         AND a.status='active' AND EXISTS(SELECT 1 FROM skyjo_legacy_import WHERE closes_at>clock_timestamp())
         FOR UPDATE OF l",
    ).bind(&body.username).fetch_optional(&mut *tx).await?;
    let stored = row
        .as_ref()
        .and_then(|row| row.get::<Option<String>, _>("password_hash"));
    let locked_until = row
        .as_ref()
        .and_then(|row| row.get::<Option<chrono::DateTime<Utc>>, _>("locked_until"));
    if locked_until.is_some_and(|until| until > Utc::now()) {
        tx.commit().await?;
        return Err(denied());
    }
    let hash = stored.clone().unwrap_or_else(|| DUMMY_HASH.clone());
    let password = body.password;
    let permit = VERIFY_SLOTS.acquire().await.map_err(|_| auth::internal())?;
    let matches = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let parsed = PasswordHash::new(&hash).map_err(|_| auth::internal())?;
        match Argon2::default().verify_password(password.as_bytes(), &parsed) {
            Ok(()) => Ok(true),
            Err(argon2::password_hash::Error::Password) => Ok(false),
            Err(error) => {
                tracing::error!(?error, "invalid stored legacy Argon2 hash");
                Err(auth::internal())
            }
        }
    })
    .await
    .map_err(|_| auth::internal())??;
    let Some(row) = row.filter(|_| stored.is_some()) else {
        tx.commit().await?;
        return Err(denied());
    };
    let legacy: Uuid = row.get("legacy_user_id");
    if !matches {
        let previous = if locked_until.is_some() {
            0
        } else {
            row.get::<i32, _>("failed_attempts")
        };
        sqlx::query(
            "UPDATE skyjo_legacy_users SET failed_attempts=$2,
             locked_until=CASE WHEN $2>=10 THEN now()+interval '1 hour' ELSE NULL END WHERE legacy_user_id=$1",
        ).bind(legacy).bind(previous+1).execute(&mut *tx).await?;
        tx.commit().await?;
        return Err(denied());
    }
    if row.get::<bool, _>("needs_rename") && body.name.is_none() {
        tx.commit().await?;
        return Err(auth::bad("legacy_rename_required"));
    }
    sqlx::query(
        "UPDATE skyjo_legacy_users SET failed_attempts=0,locked_until=NULL WHERE legacy_user_id=$1",
    )
    .bind(legacy)
    .execute(&mut *tx)
    .await?;
    let binding = auth::random_token();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO auth_flows(id,op,account_id,legacy_user_id,claim_name,browser_binding_hash,
         pkce_verifier,oidc_nonce,return_to,provider,expires_at)
         VALUES($1,'claim',$2,$3,$4,$5,'','',$6,'skyjo-claim',now()+interval '10 minutes')",
    )
    .bind(id)
    .bind(row.get::<Uuid, _>("account_id"))
    .bind(legacy)
    .bind(body.name)
    .bind(auth::hash(&binding))
    .bind(return_to)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let mut response = Json(json!({"ok":true,"expires_in":600})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        auth::cookie_header(FLOW_COOKIE, &binding, 600)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Exchange the password proof once; changing browser or starting twice fails.
pub async fn continue_claim(
    state: &AuthState,
    headers: &HeaderMap,
    provider: &str,
    return_to: &str,
) -> ApiResult<(Flow, String)> {
    let binding = auth::cookie(headers, FLOW_COOKIE).ok_or_else(auth::unauthorized)?;
    let mut tx = state.db.begin().await?;
    let mut flow: Flow = sqlx::query_as(
        "SELECT * FROM auth_flows WHERE browser_binding_hash=$1 AND provider='skyjo-claim'
         AND op='claim' AND consumed_at IS NULL AND expires_at>now() FOR UPDATE",
    )
    .bind(auth::hash(binding))
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(auth::unauthorized)?;
    if flow.return_to != return_to {
        return Err(auth::bad("invalid_return_to"));
    }
    let binding = auth::random_token();
    flow.browser_binding_hash = auth::hash(&binding);
    flow.provider = Some(provider.into());
    flow.pkce_verifier = auth::random_token();
    flow.oidc_nonce = auth::random_token();
    sqlx::query("UPDATE auth_flows SET provider=$2,browser_binding_hash=$3,pkce_verifier=$4,oidc_nonce=$5 WHERE id=$1")
        .bind(flow.id).bind(provider).bind(&flow.browser_binding_hash).bind(&flow.pkce_verifier)
        .bind(&flow.oidc_nonce).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok((flow, binding))
}

/// Called in the credential-insertion transaction, under the signing-key lock.
pub async fn complete_claim(tx: &mut Transaction<'_, Postgres>, flow: &Flow) -> ApiResult<Uuid> {
    if flow.op != "claim" || flow.expires_at <= Utc::now() || flow.consumed_at.is_some() {
        return Err(auth::unauthorized());
    }
    let legacy = flow.legacy_user_id.ok_or_else(auth::unauthorized)?;
    let row = sqlx::query(
        "SELECT account_id,needs_rename FROM skyjo_legacy_users
         WHERE legacy_user_id=$1 AND claimed_at IS NULL AND password_hash IS NOT NULL
         AND EXISTS(SELECT 1 FROM skyjo_legacy_import WHERE closes_at>clock_timestamp()) FOR UPDATE",
    )
    .bind(legacy)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(denied)?;
    let id: Uuid = row.get("account_id");
    if flow.account_id != Some(id)
        || (row.get::<bool, _>("needs_rename") && flow.claim_name.is_none())
        || flow
            .claim_name
            .as_ref()
            .is_some_and(|name| !crate::social::valid_name(name))
    {
        return Err(auth::unauthorized());
    }
    if let Some(name) = &flow.claim_name {
        let previous: String =
            sqlx::query_scalar("SELECT name::text FROM accounts WHERE id=$1 FOR UPDATE")
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
        let held: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM held_names WHERE name=$1 AND until_at>now() AND account_id<>$2)")
            .bind(name).bind(id).fetch_one(&mut **tx).await?;
        if held {
            return Err(auth::conflict("name_unavailable"));
        }
        if !previous.eq_ignore_ascii_case(name) {
            sqlx::query("INSERT INTO held_names(name,account_id,until_at) VALUES($1,$2,now()+interval '90 days') ON CONFLICT(name) DO UPDATE SET until_at=excluded.until_at")
                .bind(previous).bind(id).execute(&mut **tx).await?;
        }
    }
    let updated = sqlx::query(
        "UPDATE accounts SET kind='full',name=coalesce($2,name),name_changed_at=CASE WHEN $2::text IS NULL THEN name_changed_at ELSE now() END
         WHERE id=$1 AND kind='legacy_unclaimed' AND status='active'",
    ).bind(id).bind(&flow.claim_name).execute(&mut **tx).await.map_err(|error| {
        if error.as_database_error().is_some_and(|error| error.is_unique_violation()) {
            auth::conflict("name_unavailable")
        } else {
            ApiError::from(error)
        }
    })?;
    if updated.rows_affected() != 1 {
        return Err(denied());
    }
    sqlx::query("UPDATE skyjo_legacy_users SET claimed_at=now(),password_hash=NULL,needs_rename=false WHERE legacy_user_id=$1")
        .bind(legacy).execute(&mut **tx).await?;
    crate::admin::audit(
        tx,
        Some(id),
        "skyjo_legacy_claim",
        &legacy.to_string(),
        json!({}),
    )
    .await?;
    Ok(id)
}

pub async fn purge(db: &PgPool) -> ApiResult<u64> {
    let result = sqlx::query(
        "UPDATE skyjo_legacy_users SET password_hash=NULL WHERE password_hash IS NOT NULL
         AND EXISTS(SELECT 1 FROM skyjo_legacy_import WHERE closes_at<=now())",
    )
    .execute(db)
    .await?;
    Ok(result.rows_affected())
}

pub async fn revoke_previous_session(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
) -> ApiResult<()> {
    if let Some(token) = auth::cookie(headers, auth::REFRESH_COOKIE) {
        // A concurrent refresh may already have rotated this request's cookie.
        let sid: Option<Uuid> =
            sqlx::query_scalar("SELECT session_id FROM refresh_tokens WHERE token_hash=$1")
                .bind(auth::hash(token))
                .fetch_optional(&mut **tx)
                .await?;
        if let Some(sid) = sid {
            auth::revoke(tx, sid).await?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct MapQuery {
    after: Option<Uuid>,
    limit: Option<i64>,
}
#[derive(Serialize, sqlx::FromRow)]
pub struct Mapping {
    pub legacy_user_id: Uuid,
    pub account_id: Uuid,
}
pub async fn mapping(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<MapQuery>,
) -> ApiResult<Response> {
    if crate::matches::game(&state, &headers).await? != "skyjo" {
        return Err(ApiError::forbidden());
    }
    let limit = query.limit.unwrap_or(500);
    if !(1..=1000).contains(&limit) {
        return Err(ApiError::bad("invalid_limit"));
    }
    let mut mappings: Vec<Mapping> = sqlx::query_as(
        "SELECT legacy_user_id,account_id FROM skyjo_legacy_users
         WHERE $1::uuid IS NULL OR legacy_user_id>$1 ORDER BY legacy_user_id LIMIT $2",
    )
    .bind(query.after)
    .bind(limit + 1)
    .fetch_all(&state.db)
    .await?;
    let next = if mappings.len() > limit as usize {
        mappings.truncate(limit as usize);
        mappings.last().map(|mapping| mapping.legacy_user_id)
    } else {
        None
    };
    let mut response = Json(json!({"mappings":mappings,"next_cursor":next})).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use argon2::password_hash::{PasswordHasher, SaltString};
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    fn hash() -> String {
        static HASH: LazyLock<String> = LazyLock::new(|| {
            Argon2::default()
                .hash_password(
                    b"old Skyjo password",
                    &SaltString::encode_b64(b"skyjo-test-salt!").unwrap(),
                )
                .unwrap()
                .to_string()
        });
        HASH.clone()
    }

    fn user(id: Uuid, name: &str) -> LegacyUser {
        LegacyUser {
            id,
            username: name.into(),
            password_hash: hash(),
        }
    }

    async fn request(
        state: &AuthState,
        path: &str,
        body: Option<Value>,
        cookies: &str,
    ) -> Response {
        let mut builder = Request::builder().uri(path).extension(ConnectInfo(
            "203.0.113.12:54321".parse::<SocketAddr>().unwrap(),
        ));
        if !cookies.is_empty() {
            builder = builder.header(header::COOKIE, cookies);
        }
        let request = if let Some(body) = body {
            builder
                .method("POST")
                .header(header::ORIGIN, &state.public_origin)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .unwrap()
        } else {
            builder.body(Body::empty()).unwrap()
        };
        auth::router(state.clone()).oneshot(request).await.unwrap()
    }
    fn cookies(response: &Response) -> String {
        response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.to_str().unwrap().split(';').next().unwrap())
            .collect::<Vec<_>>()
            .join("; ")
    }
    async fn json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
    async fn proof(state: &AuthState, username: &str, name: Option<&str>) -> Response {
        let mut body = json!({"username":username,"password":"old Skyjo password","return_to":"/"});
        if let Some(name) = name {
            body["name"] = json!(name);
        }
        request(state, "/v1/auth/claim/skyjo", Some(body), "").await
    }
    async fn unclaimed(db: &PgPool, legacy: Uuid) {
        let row=sqlx::query("SELECT a.kind,l.password_hash,l.claimed_at FROM skyjo_legacy_users l JOIN accounts a ON a.id=l.account_id WHERE legacy_user_id=$1")
            .bind(legacy).fetch_one(db).await.unwrap();
        assert_eq!(row.get::<String, _>("kind"), "legacy_unclaimed");
        assert!(row.get::<Option<String>, _>("password_hash").is_some());
        assert!(
            row.get::<Option<chrono::DateTime<Utc>>, _>("claimed_at")
                .is_none()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn import_is_additive_immutable_and_preserves_case_sensitive_logins(db: PgPool) {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let c = Uuid::new_v4();
        let result = import_skyjo(
            &db,
            vec![user(a, "Alice"), user(b, "alice"), user(c, "invalid name")],
        )
        .await
        .unwrap();
        assert_eq!(result.imported, 3);
        let rows=sqlx::query("SELECT l.legacy_user_id,l.account_id,l.needs_rename,a.kind,a.name::text FROM skyjo_legacy_users l JOIN accounts a ON a.id=l.account_id ORDER BY legacy_username")
            .fetch_all(&db).await.unwrap();
        assert_eq!(
            rows.iter()
                .filter(|r| r.get::<bool, _>("needs_rename"))
                .count(),
            2
        );
        assert!(
            rows.iter()
                .all(|r| r.get::<String, _>("kind") == "legacy_unclaimed")
        );
        let original: Uuid = rows
            .iter()
            .find(|r| r.get::<Uuid, _>("legacy_user_id") == a)
            .unwrap()
            .get("account_id");
        let result = import_skyjo(&db, vec![user(a, "Alice"), user(b, "alice")])
            .await
            .unwrap();
        assert_eq!((result.imported, result.existing), (0, 2));
        assert!(import_skyjo(&db, vec![user(a, "renamed")]).await.is_err());
        assert!(
            sqlx::query("UPDATE skyjo_legacy_users SET account_id=$2 WHERE legacy_user_id=$1")
                .bind(a)
                .bind(Uuid::new_v4())
                .execute(&db)
                .await
                .is_err()
        );
        let mapped: Uuid =
            sqlx::query_scalar("SELECT account_id FROM skyjo_legacy_users WHERE legacy_user_id=$1")
                .bind(a)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(original, mapped);
        let methods:i64=sqlx::query_scalar("SELECT (SELECT count(*) FROM sessions)+(SELECT count(*) FROM passkeys)+(SELECT count(*) FROM oauth_identities)")
            .fetch_one(&db).await.unwrap();
        assert_eq!(methods, 0);
        let mut invalid = user(Uuid::new_v4(), "bad-hash");
        invalid.password_hash = "not PHC".into();
        assert!(
            import_skyjo(&db, vec![user(Uuid::new_v4(), "good"), invalid])
                .await
                .is_err()
        );
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM skyjo_legacy_users")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(count, 3);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn claim_requires_csrf_password_browser_and_unexpired_single_use_proof(db: PgPool) {
        let state = auth::tests::state(db);
        let legacy = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "Alice")])
            .await
            .unwrap();
        let invalid = Request::builder()
            .method("POST")
            .uri("/v1/auth/claim/skyjo")
            .extension(ConnectInfo(
                "203.0.113.1:1234".parse::<SocketAddr>().unwrap(),
            ))
            .header(header::ORIGIN, "https://evil.example")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"username":"Alice","password":"old Skyjo password"}).to_string(),
            ))
            .unwrap();
        assert_eq!(
            auth::router(state.clone())
                .oneshot(invalid)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        for (name, password) in [("ALICE", "old Skyjo password"), ("Alice", "wrong")] {
            let response = request(
                &state,
                "/v1/auth/claim/skyjo",
                Some(json!({"username":name,"password":password})),
                "",
            )
            .await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            assert!(cookies(&response).is_empty());
        }
        let response = proof(&state, "Alice", None).await;
        assert_eq!(response.status(), StatusCode::OK);
        let binding = cookies(&response);
        let start = json!({"op":"claim","return_to":"/"});
        assert_eq!(
            request(
                &state,
                "/v1/auth/passkeys/register/start",
                Some(start.clone()),
                ""
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        let response = request(
            &state,
            "/v1/auth/passkeys/register/start",
            Some(start.clone()),
            &binding,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let registered_binding = cookies(&response);
        let id = json(response).await["id"].as_str().unwrap().to_owned();
        assert_eq!(
            request(
                &state,
                "/v1/auth/passkeys/register/start",
                Some(start),
                &binding
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        sqlx::query(
            "UPDATE auth_flows SET expires_at=now()-interval '1 second' WHERE id=$1::text::uuid",
        )
        .bind(&id)
        .execute(&state.db)
        .await
        .unwrap();
        let headers = HeaderMap::from_iter([(
            header::COOKIE,
            HeaderValue::from_str(&registered_binding).unwrap(),
        )]);
        let mut tx = state.db.begin().await.unwrap();
        assert!(
            oauth::lock_flow(
                &mut tx,
                &headers,
                Uuid::parse_str(&id).unwrap(),
                "passkey-register"
            )
            .await
            .is_err()
        );
        tx.rollback().await.unwrap();
        unclaimed(&state.db, legacy).await;
    }

    async fn register_claim(
        state: &AuthState,
        username: &str,
        name: Option<&str>,
    ) -> (Value, String, Value) {
        use webauthn_authenticator_rs::{WebauthnAuthenticator, softpasskey::SoftPasskey};
        let verified = proof(state, username, name).await;
        assert_eq!(verified.status(), StatusCode::OK);
        let response = request(
            state,
            "/v1/auth/passkeys/register/start",
            Some(json!({"op":"claim","return_to":"/"})),
            &cookies(&verified),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let binding = cookies(&response);
        let start = json(response).await;
        let mut authenticator = WebauthnAuthenticator::new(SoftPasskey::new(true));
        let mut options = json!({"publicKey":start["publicKey"]});
        assert_eq!(
            options["publicKey"]["authenticatorSelection"]["residentKey"],
            "required"
        );
        assert_eq!(
            options["publicKey"]["authenticatorSelection"]["userVerification"],
            "required"
        );
        // This software token signs real UV attestations, but cannot store resident keys.
        options["publicKey"]["authenticatorSelection"]["residentKey"] = json!("discouraged");
        options["publicKey"]["authenticatorSelection"]["requireResidentKey"] = json!(false);
        let credential = authenticator
            .do_registration(
                url::Url::parse(&state.public_origin).unwrap(),
                serde_json::from_value(options).unwrap(),
            )
            .unwrap();
        (start, binding, serde_json::to_value(credential).unwrap())
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn passkey_claim_is_atomic_renames_and_revokes_old_guest(db: PgPool) {
        let state = auth::tests::state(db);
        state.initialize_keys().await.unwrap();
        let legacy = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "invalid name")])
            .await
            .unwrap();
        let missing = proof(&state, "invalid name", None).await;
        assert_eq!(json(missing).await["error"], "legacy_rename_required");
        let (start, binding, credential) =
            register_claim(&state, "invalid name", Some("SkyjoAlice")).await;
        let mut tx = state.db.begin().await.unwrap();
        let guest = auth::create_guest(&mut tx).await.unwrap();
        let (sid, refresh, _) = auth::create_session(&mut tx, &guest, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        sqlx::query("UPDATE refresh_tokens SET rotated_at=now() WHERE session_id=$1")
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        let headers = format!("{binding}; {}={refresh}", auth::REFRESH_COOKIE);
        let body = json!({"id":start["id"],"credential":credential});
        let response = request(
            &state,
            "/v1/auth/passkeys/register/finish",
            Some(body.clone()),
            &headers,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let new_cookies = cookies(&response);
        let result = json(response).await;
        let account: Uuid =
            sqlx::query_scalar("SELECT account_id FROM skyjo_legacy_users WHERE legacy_user_id=$1")
                .bind(legacy)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(result["account"]["id"], account.to_string());
        assert_eq!(result["account"]["name"], "SkyjoAlice");
        assert_ne!(account, guest.id);
        let claimed:bool=sqlx::query_scalar("SELECT claimed_at IS NOT NULL AND password_hash IS NULL FROM skyjo_legacy_users WHERE legacy_user_id=$1")
            .bind(legacy).fetch_one(&state.db).await.unwrap();
        assert!(claimed);
        let revoked: bool =
            sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM sessions WHERE id=$1")
                .bind(sid)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert!(revoked);
        assert_eq!(
            request(
                &state,
                "/v1/auth/passkeys/register/finish",
                Some(body),
                &headers
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
        let current = auth::current_session(
            &state,
            &HeaderMap::from_iter([(header::COOKIE, HeaderValue::from_str(&new_cookies).unwrap())]),
        )
        .await
        .unwrap();
        assert_eq!(current.1.id, account);
        assert_eq!(
            import_skyjo(&state.db, vec![user(legacy, "invalid name")])
                .await
                .unwrap()
                .existing,
            1
        );
        let hash: Option<String> = sqlx::query_scalar(
            "SELECT password_hash FROM skyjo_legacy_users WHERE legacy_user_id=$1",
        )
        .bind(legacy)
        .fetch_one(&state.db)
        .await
        .unwrap();
        assert!(hash.is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn credential_conflict_rolls_back_claim_and_hash_erasure(db: PgPool) {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let state = auth::tests::state(db);
        state.initialize_keys().await.unwrap();
        let legacy = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "Alice")])
            .await
            .unwrap();
        let (start, binding, credential) = register_claim(&state, "Alice", None).await;
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO accounts(id,kind,name) VALUES($1,'full','AlreadyLinked')")
            .bind(other)
            .execute(&state.db)
            .await
            .unwrap();
        let cred_id = URL_SAFE_NO_PAD
            .decode(credential["rawId"].as_str().unwrap())
            .unwrap();
        sqlx::query("INSERT INTO passkeys(cred_id,account_id,passkey) VALUES($1,$2,'{}')")
            .bind(cred_id)
            .bind(other)
            .execute(&state.db)
            .await
            .unwrap();
        let response = request(
            &state,
            "/v1/auth/passkeys/register/finish",
            Some(json!({"id":start["id"],"credential":credential})),
            &binding,
        )
        .await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        unclaimed(&state.db, legacy).await;
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(sessions, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn claim_attempts_have_durable_user_ip_limits_and_lockout(db: PgPool) {
        let state = auth::tests::state(db);
        let legacy = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "Alice")])
            .await
            .unwrap();
        for round in 0..2 {
            for _ in 0..5 {
                let response = request(
                    &state,
                    "/v1/auth/claim/skyjo",
                    Some(json!({"username":"Alice","password":"wrong"})),
                    "",
                )
                .await;
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
            if round == 0 {
                assert_eq!(
                    proof(&state, "Alice", None).await.status(),
                    StatusCode::TOO_MANY_REQUESTS
                );
                sqlx::query("DELETE FROM rate_limits WHERE bucket='skyjo-claim-user'")
                    .execute(&state.db)
                    .await
                    .unwrap();
            }
        }
        let locked:bool=sqlx::query_scalar("SELECT failed_attempts=10 AND locked_until>now()+interval '59 minutes' FROM skyjo_legacy_users WHERE legacy_user_id=$1")
            .bind(legacy).fetch_one(&state.db).await.unwrap();
        assert!(locked);
        sqlx::query("DELETE FROM rate_limits WHERE bucket='skyjo-claim-user'")
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(
            proof(&state, "Alice", None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        sqlx::query("DELETE FROM rate_limits")
            .execute(&state.db)
            .await
            .unwrap();
        for n in 0..20 {
            let response = proof(&state, &format!("unknown{n}"), None).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert_eq!(
            proof(&state, "different-unknown", None).await.status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        unclaimed(&state.db, legacy).await;
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn claim_window_closes_even_for_pending_proof_and_purges_without_resurrection(
        db: PgPool,
    ) {
        let state = auth::tests::state(db);
        let legacy = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "Alice")])
            .await
            .unwrap();
        let verified = proof(&state, "Alice", None).await;
        assert_eq!(verified.status(), StatusCode::OK);
        let headers = HeaderMap::from_iter([(
            header::COOKIE,
            HeaderValue::from_str(&cookies(&verified)).unwrap(),
        )]);
        let (flow, _) = continue_claim(&state, &headers, "passkey-register", "/")
            .await
            .unwrap();
        sqlx::query("UPDATE skyjo_legacy_import SET closes_at=now()-interval '1 second'")
            .execute(&state.db)
            .await
            .unwrap();
        let mut tx = state.db.begin().await.unwrap();
        assert!(complete_claim(&mut tx, &flow).await.is_err());
        tx.rollback().await.unwrap();
        assert_eq!(
            proof(&state, "Alice", None).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(purge(&state.db).await.unwrap(), 1);
        assert_eq!(purge(&state.db).await.unwrap(), 0);
        assert_eq!(
            import_skyjo(&state.db, vec![user(legacy, "Alice")])
                .await
                .unwrap()
                .existing,
            1
        );
        assert!(
            import_skyjo(&state.db, vec![user(Uuid::new_v4(), "NewUser")])
                .await
                .is_err()
        );
        let stored: Option<String> =
            sqlx::query_scalar("SELECT password_hash FROM skyjo_legacy_users")
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert!(stored.is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn map_is_paginated_skyjo_only_and_contains_no_credentials(db: PgPool) {
        use sha2::Digest;
        use std::sync::Arc;
        use tokio::sync::Mutex;
        let auth = auth::tests::state(db.clone());
        import_skyjo(
            &db,
            vec![user(Uuid::new_v4(), "Alice"), user(Uuid::new_v4(), "Bob")],
        )
        .await
        .unwrap();
        for game in ["skyjo", "sorry"] {
            sqlx::query(
                "INSERT INTO games(id,display_name,origin,credential_hash) VALUES($1,$1,$2,$3)",
            )
            .bind(game)
            .bind(format!("https://{game}.example"))
            .bind(Sha256::digest(format!("{game}-credential")).to_vec())
            .execute(&db)
            .await
            .unwrap();
        }
        let config = crate::config::Config {
            public_origin: auth.public_origin.clone(),
            public_bind: "127.0.0.1:8080".parse().unwrap(),
            internal_bind: "127.0.0.2:8081".parse().unwrap(),
            database_url: "unused".into(),
            games: vec![],
            vapid_key: None,
            vapid_subject: "https://accounts.example".into(),
            vapid_public_key: None,
        };
        let state = AppState {
            db,
            auth,
            config: Arc::new(config),
            queue: Arc::new(Mutex::new(crate::queue::Matchmaker::default())),
            shutdown: tokio::sync::watch::channel(false).1,
        };
        let app = crate::http::internal_routes().with_state(state);
        for (credential, expected) in [
            ("", StatusCode::UNAUTHORIZED),
            ("sorry-credential", StatusCode::FORBIDDEN),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/internal/v1/legacy/skyjo/map")
                        .header(header::AUTHORIZATION, format!("Bearer {credential}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/internal/v1/legacy/skyjo/map?limit=1")
                    .header(header::AUTHORIZATION, "Bearer skyjo-credential")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let first = json(response).await;
        assert_eq!(first["mappings"].as_array().unwrap().len(), 1);
        assert_eq!(first["mappings"][0].as_object().unwrap().len(), 2);
        let cursor = first["next_cursor"].as_str().unwrap();
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!(
                        "/internal/v1/legacy/skyjo/map?limit=1&after={cursor}"
                    ))
                    .header(header::AUTHORIZATION, "Bearer skyjo-credential")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let second = json(response).await;
        assert_eq!(second["mappings"].as_array().unwrap().len(), 1);
        assert_ne!(
            first["mappings"][0]["legacy_user_id"],
            second["mappings"][0]["legacy_user_id"]
        );
        assert!(second["next_cursor"].is_null());
    }

    #[cfg(feature = "dev-fake")]
    async fn fake_callback(state: &AuthState, binding: &str, subject: &str) -> (String, String) {
        let response = request(
            state,
            "/v1/auth/flows",
            Some(json!({"op":"claim","provider":"dev-fake","dev_subject":subject,"return_to":"/"})),
            binding,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let binding = cookies(&response);
        let start = json(response).await;
        // The router under test is mounted without the site's `/accounts` prefix.
        let local = |url: &str| url.replace("/accounts/", "/");
        let response = request(
            state,
            &local(start["url"].as_str().unwrap()),
            None,
            &binding,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        (
            local(response.headers()[header::LOCATION].to_str().unwrap()),
            binding,
        )
    }

    #[cfg(feature = "dev-fake")]
    #[sqlx::test(migrations = "./migrations")]
    async fn oauth_claim_race_has_one_winner_and_rejects_already_linked_identities(db: PgPool) {
        let mut state = auth::tests::state(db);
        state.public_origin = "https://accounts.localhost".into();
        state.initialize_keys().await.unwrap();
        let legacy = Uuid::new_v4();
        let blocked = Uuid::new_v4();
        import_skyjo(&state.db, vec![user(legacy, "Alice"), user(blocked, "Bob")])
            .await
            .unwrap();
        let a = proof(&state, "Alice", None).await;
        let b = proof(&state, "Alice", None).await;
        let (callback_a, cookie_a) = fake_callback(&state, &cookies(&a), "alice-a").await;
        let (callback_b, cookie_b) = fake_callback(&state, &cookies(&b), "alice-b").await;
        let (a, b) = tokio::join!(
            request(&state, &callback_a, None, &cookie_a),
            request(&state, &callback_b, None, &cookie_b),
        );
        assert_eq!(
            [a.status(), b.status()]
                .iter()
                .filter(|s| **s == StatusCode::SEE_OTHER)
                .count(),
            1
        );
        assert_eq!(
            [a.status(), b.status()]
                .iter()
                .filter(|s| **s == StatusCode::UNAUTHORIZED)
                .count(),
            1
        );
        let linked: String =
            sqlx::query_scalar("SELECT subject FROM oauth_identities WHERE provider='dev-fake'")
                .fetch_one(&state.db)
                .await
                .unwrap();
        let proof = proof(&state, "Bob", None).await;
        let (url, binding) = fake_callback(&state, &cookies(&proof), &linked).await;
        assert_eq!(
            request(&state, &url, None, &binding).await.status(),
            StatusCode::CONFLICT
        );
        unclaimed(&state.db, blocked).await;
        assert_eq!(
            request(&state, &callback_a, None, &cookie_a).await.status(),
            StatusCode::UNAUTHORIZED
        );
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(sessions, 1);
    }
}
