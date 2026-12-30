//! Cookie-only session issuance and bearer-only authorization.
use std::{
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{Arc, RwLock},
};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::{SigningKey, pkcs8::DecodePrivateKey};
use hmac::{Hmac, Mac};
#[cfg(test)]
use jsonwebtoken::Header;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;
use webauthn_rs::prelude::{Webauthn, WebauthnBuilder};

use crate::error::{ApiError, ApiResult};

pub const REFRESH_COOKIE: &str = "__Host-acct_rt";
pub const FLOW_COOKIE: &str = "__Host-acct_flow";
pub const ACCESS_TTL: i64 = 600;
pub const GRACE_SECONDS: i64 = 30;
/// How old a refresh token gets before a caller without the shared lock replaces it.
pub const UNLOCKED_ROTATE_SECONDS: i64 = 86400;

#[derive(Clone)]
pub struct AuthState {
    pub db: PgPool,
    pub public_origin: String,
    pub games: HashMap<String, String>,
    pub keys: Arc<SigningKeys>,
    pub rotate_key: Arc<[u8]>,
    pub oauth: HashMap<String, crate::oauth::ProviderConfig>,
    pub http: reqwest::Client,
    pub webauthn: Arc<Webauthn>,
    pub trusted_proxies: HashSet<IpAddr>,
}

impl AuthState {
    pub async fn initialize_keys(&self) -> ApiResult<()> {
        let result = crate::keys::initialize(self).await;
        if result.is_err() {
            self.keys.invalidate();
        }
        result
    }

    pub async fn synchronize_keys(&self) -> ApiResult<()> {
        crate::keys::synchronize(self).await
    }

    pub fn start_key_refresh(&self) -> tokio::task::JoinHandle<()> {
        let state = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                tick.tick().await;
                if let Err(error) = state.synchronize_keys().await {
                    tracing::error!(
                        ?error,
                        "signing-key synchronization failed; JWKS fails closed"
                    );
                }
            }
        })
    }

    pub fn from_env(
        db: PgPool,
        public_origin: String,
        games: HashMap<String, String>,
    ) -> anyhow::Result<Self> {
        let pem = crate::config::secret("ACCOUNTS_SIGNING_KEY")?
            .ok_or_else(|| anyhow::anyhow!("ACCOUNTS_SIGNING_KEY_FILE is required"))?;
        let kid = std::env::var("ACCOUNTS_SIGNING_KID")?;
        let next = match crate::config::secret("ACCOUNTS_NEXT_SIGNING_KEY")? {
            Some(pem) => Some((
                std::env::var("ACCOUNTS_NEXT_SIGNING_KID")?,
                pem.into_bytes(),
            )),
            None => None,
        };
        let rotate = crate::config::secret("ACCOUNTS_ROTATE_KEY")?
            .ok_or_else(|| anyhow::anyhow!("ACCOUNTS_ROTATE_KEY_FILE is required"))?;
        let rotate = hex::decode(&rotate).unwrap_or_else(|_| rotate.into_bytes());
        let mut providers = HashMap::new();
        for provider in ["discord", "github", "google"] {
            let prefix = format!("ACCOUNTS_OAUTH_{}", provider.to_uppercase());
            let id = crate::config::secret(&format!("{prefix}_CLIENT_ID"))?;
            let secret = crate::config::secret(&format!("{prefix}_CLIENT_SECRET"))?;
            match (id, secret) {
                (Some(client_id), Some(client_secret)) => {
                    providers.insert(
                        provider.into(),
                        crate::oauth::ProviderConfig {
                            client_id,
                            client_secret,
                        },
                    );
                }
                (None, None) => {}
                _ => anyhow::bail!("{prefix} requires both client ID and secret"),
            }
        }
        let trusted_proxies = match std::env::var("ACCOUNTS_TRUSTED_PROXIES") {
            Ok(value) => parse_trusted_proxies(&value)?,
            Err(std::env::VarError::NotPresent) => HashSet::new(),
            Err(error) => return Err(error.into()),
        };
        let mut state = Self::new(
            db,
            public_origin,
            games,
            kid,
            pem.into_bytes(),
            next,
            rotate,
            providers,
        )?;
        state.trusted_proxies = trusted_proxies;
        Ok(state)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: PgPool,
        public_origin: String,
        games: HashMap<String, String>,
        current_kid: String,
        current_pem: Vec<u8>,
        next: Option<(String, Vec<u8>)>,
        rotate_key: Vec<u8>,
        oauth: HashMap<String, crate::oauth::ProviderConfig>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            rotate_key.len() >= 32,
            "rotation secret must contain at least 256 bits"
        );
        let origin = url::Url::parse(&public_origin)?;
        anyhow::ensure!(
            origin.scheme() == "https"
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.origin().ascii_serialization() == public_origin,
            "public_origin must be an exact HTTPS origin"
        );
        let rp_id = origin
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("missing RP host"))?;
        let webauthn = WebauthnBuilder::new(rp_id, &origin)?
            .rp_name("Danteb games")
            .build()?;
        Ok(Self {
            db,
            public_origin,
            games,
            keys: Arc::new(SigningKeys::from_pem(current_kid, &current_pem, next)?),
            rotate_key: rotate_key.into(),
            oauth,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(std::time::Duration::from_secs(10))
                .user_agent("danteb-accounts")
                .build()?,
            webauthn: Arc::new(webauthn),
            trusted_proxies: HashSet::new(),
        })
    }
}

/// Exact addresses only. IPv4-mapped IPv6 is canonicalized to IPv4 so a dual
/// stack listener cannot assign different rate-limit identities to one peer.
pub fn parse_trusted_proxies(value: &str) -> anyhow::Result<HashSet<IpAddr>> {
    if value.trim().is_empty() {
        return Ok(HashSet::new());
    }
    value
        .split(',')
        .map(|entry| {
            let ip = entry.trim().parse::<IpAddr>().map_err(|_| {
                anyhow::anyhow!(
                    "ACCOUNTS_TRUSTED_PROXIES requires comma-separated exact IP addresses"
                )
            })?;
            Ok(canonical_ip(ip))
        })
        .collect()
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(ip) => ip
            .to_ipv4_mapped()
            .map(IpAddr::V4)
            .unwrap_or(IpAddr::V6(ip)),
        ip => ip,
    }
}

/// Forwarded data is relevant only when the actual socket peer is trusted.
/// A trusted proxy must append the address of its immediate sender, not replace
/// it with an unchecked caller-provided value.
pub fn client_ip(state: &AuthState, peer: SocketAddr, headers: &HeaderMap) -> ApiResult<IpAddr> {
    let peer = canonical_ip(peer.ip());
    if !state.trusted_proxies.contains(&peer) {
        return Ok(peer);
    }
    let mut values = headers.get_all("x-forwarded-for").iter();
    let Some(value) = values.next() else {
        return Ok(peer);
    };
    if values.next().is_some() || value.as_bytes().len() > 4096 {
        return Err(bad("invalid_forwarded_for"));
    }
    let value = value.to_str().map_err(|_| bad("invalid_forwarded_for"))?;
    let mut hops = Vec::new();
    for entry in value.split(',') {
        if hops.len() >= 32 {
            return Err(bad("invalid_forwarded_for"));
        }
        hops.push(canonical_ip(
            entry
                .trim()
                .parse::<IpAddr>()
                .map_err(|_| bad("invalid_forwarded_for"))?,
        ));
    }
    hops.into_iter()
        .rev()
        .find(|ip| !state.trusted_proxies.contains(ip))
        .ok_or_else(|| bad("forwarded_for_no_client"))
}

pub struct SigningKeys {
    /// Physical bootstrap secret slot, not necessarily the active registry key.
    pub current_kid: String,
    #[cfg(test)]
    encoding: EncodingKey,
    pub(crate) slots: HashMap<String, EncodingKey>,
    pub(crate) material: Vec<crate::keys::KeyMaterial>,
    ring: RwLock<crate::keys::RegistrySnapshot>,
}

impl SigningKeys {
    pub fn from_pem(
        kid: String,
        pem: &[u8],
        next: Option<(String, Vec<u8>)>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(!kid.is_empty(), "kid cannot be empty");
        #[cfg(test)]
        let encoding = EncodingKey::from_ed_pem(pem)?;
        let mut slots = HashMap::new();
        let mut material: Vec<crate::keys::KeyMaterial> = Vec::new();
        let mut inputs = vec![(kid.clone(), pem.to_vec())];
        if let Some(next) = next {
            anyhow::ensure!(
                next.0 != kid && !next.0.is_empty(),
                "signing kids must be distinct"
            );
            inputs.push(next);
        }
        for (id, pem) in inputs {
            let key = SigningKey::from_pkcs8_pem(std::str::from_utf8(&pem)?)?;
            let public = key.verifying_key().to_bytes();
            anyhow::ensure!(
                !material.iter().any(|entry| entry.public_key == public),
                "current and next must contain different key material"
            );
            slots.insert(id.clone(), EncodingKey::from_ed_pem(&pem)?);
            material.push(crate::keys::KeyMaterial {
                slot: if id == kid { "current" } else { "next" },
                kid: id,
                public_key: public.to_vec(),
            });
        }
        Ok(Self {
            current_kid: kid,
            #[cfg(test)]
            encoding,
            slots,
            material,
            ring: RwLock::new(crate::keys::RegistrySnapshot::default()),
        })
    }

    pub fn jwks(&self) -> Value {
        self.ring
            .read()
            .map(|ring| ring.jwks())
            .unwrap_or_else(|_| json!({"keys":[]}))
    }

    #[cfg(test)]
    pub fn sign(&self, claims: &Claims) -> ApiResult<String> {
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.current_kid.clone());
        jsonwebtoken::encode(&header, claims, &self.encoding).map_err(|_| internal())
    }

    pub fn verify(&self, token: &str, issuer: &str, audience: &str) -> ApiResult<Claims> {
        let header = jsonwebtoken::decode_header(token).map_err(|_| unauthorized())?;
        if header.alg != Algorithm::EdDSA {
            return Err(unauthorized());
        }
        let ring = self.ring.read().map_err(|_| unauthorized())?;
        let public = header
            .kid
            .as_ref()
            .and_then(|kid| ring.public_key(kid))
            .ok_or_else(unauthorized)?;
        let key = DecodingKey::from_ed_der(public);
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_issuer(&[issuer]);
        validation.set_audience(&[audience]);
        validation.leeway = 0;
        validation.set_required_spec_claims(&["iss", "sub", "aud", "iat", "exp"]);
        let claims = jsonwebtoken::decode::<Claims>(token, &key, &validation)
            .map_err(|_| unauthorized())?
            .claims;
        if claims.kv != 1
            || !matches!(claims.kind.as_str(), "guest" | "full")
            || claims.iat > Utc::now().timestamp() + 30
            || claims.exp <= claims.iat
            || claims.exp - claims.iat > ACCESS_TTL
        {
            return Err(unauthorized());
        }
        Ok(claims)
    }

    pub(crate) fn install(&self, records: Vec<crate::keys::KeyRecord>) {
        if let Ok(mut ring) = self.ring.write() {
            *ring = crate::keys::RegistrySnapshot {
                records,
                synchronized_at: Some(std::time::Instant::now()),
            };
        }
    }

    pub(crate) fn invalidate(&self) {
        if let Ok(mut ring) = self.ring.write() {
            *ring = crate::keys::RegistrySnapshot::default();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub iss: String,
    pub sub: Uuid,
    pub sid: Uuid,
    pub aud: String,
    pub kind: String,
    pub name: String,
    pub flag: Option<String>,
    pub iat: i64,
    pub exp: i64,
    pub kv: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
    pub kind: String,
    pub flag: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionRequest {
    pub embedder_origin: String,
    pub scope: Scope,
    /// The caller cannot take the lock shared by all games (embedded WebKit), so it
    /// must leave the cookie alone unless the cookie is due for replacement.
    #[serde(default)]
    pub unlocked: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    Game,
    Accounts,
}

#[derive(Serialize)]
pub struct SessionResponse {
    pub access_token: String,
    pub expires_at: i64,
    pub account: Account,
}

pub fn router(state: AuthState) -> Router {
    Router::new()
        .route("/.well-known/jwks.json", get(jwks))
        .route("/v1/session/ensure", post(ensure))
        .route("/v1/session/refresh", post(refresh))
        .route("/v1/session/logout", post(logout))
        .route("/v1/session/revoke-all", post(revoke_all))
        .route("/v1/auth/logout-all", post(revoke_all))
        .route("/v1/auth/methods/list", post(methods))
        .route(
            "/v1/auth/methods/{provider}/{subject}",
            axum::routing::delete(unlink),
        )
        .merge(crate::oauth::router())
        .merge(crate::passkeys::router())
        .merge(crate::legacy::router())
        .with_state(state)
}

/// Class A never grants CORS and never uses same-site cookies as CSRF proof.
pub fn class_a(state: &AuthState, headers: &HeaderMap) -> ApiResult<()> {
    if headers.get_all(header::ORIGIN).iter().count() != 1
        || headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) != Some(&state.public_origin)
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "invalid_origin".into()));
    }
    let media = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(str::trim);
    if !media.is_some_and(|s| s.eq_ignore_ascii_case("application/json")) {
        return Err(ApiError(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "json_required".into(),
        ));
    }
    Ok(())
}

pub fn require_csrf(state: &AuthState, headers: &HeaderMap) -> ApiResult<()> {
    class_a(state, headers)
}

pub async fn verify_cookie(state: &AuthState, headers: &HeaderMap) -> ApiResult<Claims> {
    let (sid, account) = current_session(state, headers).await?;
    let now = Utc::now().timestamp();
    Ok(Claims {
        iss: state.public_origin.clone(),
        sub: account.id,
        sid,
        aud: "accounts".into(),
        kind: account.kind,
        name: account.name,
        flag: account.flag,
        iat: now,
        exp: now + ACCESS_TTL,
        kv: 1,
    })
}

pub async fn verify_bearer(state: &AuthState, headers: &HeaderMap) -> ApiResult<Claims> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty())
        .ok_or_else(unauthorized)?;
    state.synchronize_keys().await?;
    let claims = state.keys.verify(token, &state.public_origin, "accounts")?;
    let kid = jsonwebtoken::decode_header(token)
        .map_err(|_| unauthorized())?
        .kid
        .ok_or_else(unauthorized)?;
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions s JOIN accounts a ON a.id=s.account_id
         WHERE s.id=$1 AND s.account_id=$2 AND s.revoked_at IS NULL
         AND s.expires_at>now() AND a.status='active' AND a.kind IN ('guest','full')
         AND EXISTS(SELECT 1 FROM signing_keys k WHERE k.kid=$3 AND k.removed_at IS NULL
            AND (k.state IN ('current','published') OR (k.state='retiring' AND k.retire_at>now()))))",
    )
    .bind(claims.sid)
    .bind(claims.sub)
    .bind(kid)
    .fetch_one(&state.db)
    .await?;
    if !valid {
        return Err(unauthorized());
    }
    Ok(claims)
}

pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let mut found = None;
    for line in headers.get_all(header::COOKIE) {
        for entry in line.to_str().ok()?.split(';') {
            let Some((key, value)) = entry.trim().split_once('=') else {
                continue;
            };
            if key == name {
                if found.is_some() {
                    return None;
                }
                found = Some(value.to_owned());
            }
        }
    }
    found
}

pub fn hash(value: impl AsRef<[u8]>) -> Vec<u8> {
    Sha256::digest(value.as_ref()).to_vec()
}
pub fn random_token() -> String {
    let mut bytes = [0; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}
pub fn cookie_header(name: &str, value: &str, max_age: i64) -> ApiResult<HeaderValue> {
    HeaderValue::from_str(&format!(
        "{name}={value}; Secure; HttpOnly; Path=/; SameSite=Lax; Max-Age={max_age}"
    ))
    .map_err(|_| internal())
}
pub fn unauthorized() -> ApiError {
    ApiError(StatusCode::UNAUTHORIZED, "unauthorized".into())
}
pub fn internal() -> ApiError {
    ApiError(
        StatusCode::INTERNAL_SERVER_ERROR,
        "authentication_failed".into(),
    )
}
pub fn bad(code: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, code.into())
}
pub fn conflict(code: &str) -> ApiError {
    ApiError(StatusCode::CONFLICT, code.into())
}

pub fn successor(key: &[u8], token: &str, family: Uuid, generation: i32) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"accounts-refresh-v1\0");
    mac.update(token.as_bytes());
    mac.update(family.as_bytes());
    mac.update(&generation.to_be_bytes());
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Rotation {
    Rotate,
    Retry,
    Stale,
    Reuse,
}
pub fn rotation(
    rotated_at: Option<DateTime<Utc>>,
    next_rotated: bool,
    now: DateTime<Utc>,
) -> Rotation {
    match rotated_at {
        None => Rotation::Rotate,
        Some(at) if now.signed_duration_since(at) > Duration::seconds(GRACE_SECONDS) => {
            Rotation::Reuse
        }
        Some(_) if next_rotated => Rotation::Stale,
        Some(_) => Rotation::Retry,
    }
}

/// Whether an unlocked caller goes on using its token. Responses to two such callers
/// can arrive out of order, and a restored old cookie looks like token theft, so they
/// change the cookie as rarely as keeping the session alive allows.
fn unlocked_keeps_token(action: &Rotation, created_at: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    *action == Rotation::Rotate
        && now.signed_duration_since(created_at) < Duration::seconds(UNLOCKED_ROTATE_SECONDS)
}

pub fn audience<'a>(state: &'a AuthState, request: &SessionRequest) -> ApiResult<&'a str> {
    if matches!(request.scope, Scope::Accounts) && request.embedder_origin == state.public_origin {
        return Ok("accounts");
    }
    let game = state
        .games
        .get(&request.embedder_origin)
        .ok_or_else(|| bad("unknown_embedder"))?;
    Ok(match request.scope {
        Scope::Game => game,
        Scope::Accounts => "accounts",
    })
}

pub async fn current_session(state: &AuthState, headers: &HeaderMap) -> ApiResult<(Uuid, Account)> {
    let token = cookie(headers, REFRESH_COOKIE).ok_or_else(unauthorized)?;
    let row = sqlx::query(
        "SELECT s.id AS sid,a.id,a.name::text,a.kind,a.flag FROM refresh_tokens r
         JOIN sessions s ON s.id=r.session_id JOIN accounts a ON a.id=s.account_id
         WHERE r.token_hash=$1 AND r.rotated_at IS NULL AND s.revoked_at IS NULL
         AND s.expires_at>now() AND a.status='active' AND a.kind IN ('full','guest')",
    )
    .bind(hash(token))
    .fetch_optional(&state.db)
    .await?
    .ok_or_else(unauthorized)?;
    Ok((
        row.get("sid"),
        Account {
            id: row.get("id"),
            name: row.get("name"),
            kind: row.get("kind"),
            flag: row.get("flag"),
        },
    ))
}

pub async fn require_reauth(state: &AuthState, sid: Uuid, passkey: bool) -> ApiResult<()> {
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=$1 AND revoked_at IS NULL
         AND expires_at>now() AND reauth_at>now()-interval '5 minutes'
         AND (NOT $2 OR reauth_method='passkey'))",
    )
    .bind(sid)
    .bind(passkey)
    .fetch_one(&state.db)
    .await?;
    if !valid {
        return Err(ApiError(StatusCode::FORBIDDEN, "reauth_required".into()));
    }
    Ok(())
}

pub async fn lock_session(
    tx: &mut Transaction<'_, Postgres>,
    sid: Uuid,
    account_id: Uuid,
    recent: bool,
) -> ApiResult<()> {
    let valid: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM sessions WHERE id=$1 AND account_id=$2 AND revoked_at IS NULL
         AND expires_at>now() AND (NOT $3 OR reauth_at>now()-interval '5 minutes') FOR UPDATE",
    )
    .bind(sid)
    .bind(account_id)
    .bind(recent)
    .fetch_optional(&mut **tx)
    .await?;
    if valid.is_none() {
        return Err(unauthorized());
    }
    Ok(())
}

pub async fn revoke(tx: &mut Transaction<'_, Postgres>, sid: Uuid) -> ApiResult<()> {
    let changed =
        sqlx::query("UPDATE sessions SET revoked_at=now() WHERE id=$1 AND revoked_at IS NULL")
            .bind(sid)
            .execute(&mut **tx)
            .await?
            .rows_affected();
    if changed != 0 {
        sqlx::query("INSERT INTO revocations(kind,subject,until) VALUES('sid',$1,now()+interval '15 minutes')")
            .bind(sid.to_string()).execute(&mut **tx).await?;
    }
    Ok(())
}

pub async fn create_session(
    tx: &mut Transaction<'_, Postgres>,
    account: &Account,
    kid: &str,
    reauth_method: Option<&str>,
) -> ApiResult<(Uuid, String, i64)> {
    if !matches!(account.kind.as_str(), "guest" | "full") {
        return Err(unauthorized());
    }
    let sid = Uuid::new_v4();
    let token = random_token();
    let lifetime = lifetime(&account.kind);
    sqlx::query("INSERT INTO sessions(id,account_id,family_id,expires_at,signing_kid,reauth_at,reauth_method)
        VALUES($1,$2,$3,now()+make_interval(secs=>$4),$5,CASE WHEN $6::text IS NULL THEN NULL ELSE now() END,$6)")
        .bind(sid).bind(account.id).bind(Uuid::new_v4()).bind(lifetime as f64)
        .bind(kid).bind(reauth_method).execute(&mut **tx).await?;
    sqlx::query("INSERT INTO refresh_tokens(token_hash,session_id,generation) VALUES($1,$2,0)")
        .bind(hash(&token))
        .bind(sid)
        .execute(&mut **tx)
        .await?;
    Ok((sid, token, lifetime))
}

pub async fn create_guest(tx: &mut Transaction<'_, Postgres>) -> ApiResult<Account> {
    // Friendly names can collide; the last resort cannot.
    for attempt in 0..8 {
        let id = Uuid::new_v4();
        let name = if attempt < 7 {
            guest_name(id)
        } else {
            format!("Guest-{}", &id.simple().to_string()[..12])
        };
        let inserted = sqlx::query("INSERT INTO accounts(id,kind,name) SELECT $1,'guest',$2 WHERE NOT EXISTS(SELECT 1 FROM held_names WHERE name=$2::citext AND until_at>now()) ON CONFLICT DO NOTHING")
            .bind(id)
            .bind(&name)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if inserted == 1 {
            return Ok(Account {
                id,
                name,
                kind: "guest".into(),
                flag: None,
            });
        }
    }
    Err(ApiError::conflict("name_unavailable"))
}

fn guest_name(id: Uuid) -> String {
    const FIRST: [&str; 32] = [
        "Sunny", "Happy", "Lucky", "Brave", "Clever", "Gentle", "Jolly", "Merry", "Mellow",
        "Nimble", "Plucky", "Quick", "Quiet", "Royal", "Silver", "Golden", "Snowy", "Sparkly",
        "Speedy", "Starry", "Swift", "Tidy", "Velvet", "Warm", "Witty", "Zesty", "Cosmic",
        "Dapper", "Breezy", "Bright", "Calm", "Cozy",
    ];
    const SECOND: [&str; 32] = [
        "Otter", "Panda", "Fox", "Owl", "Robin", "Badger", "Beaver", "Bunny", "Camel", "Dolphin",
        "Falcon", "Finch", "Gecko", "Heron", "Koala", "Lemur", "Llama", "Lynx", "Moose", "Newt",
        "Penguin", "Puffin", "Quail", "Rabbit", "Raven", "Seal", "Sparrow", "Swan", "Tiger",
        "Turtle", "Walrus", "Wombat",
    ];
    let bytes = id.as_bytes();
    let number = u16::from_be_bytes([bytes[2], bytes[3]]) % 900 + 100;
    format!(
        "{}{}{number}",
        FIRST[usize::from(bytes[0] % 32)],
        SECOND[usize::from(bytes[1] % 32)]
    )
}

#[cfg(test)]
mod guest_name_tests {
    #[test]
    fn guest_names_follow_the_name_rules() {
        for _ in 0..2000 {
            let name = super::guest_name(uuid::Uuid::new_v4());
            assert!(crate::social::valid_name(&name), "{name}");
        }
    }
}

pub fn lifetime(kind: &str) -> i64 {
    if kind == "guest" {
        180 * 86400
    } else {
        60 * 86400
    }
}

pub async fn session_response(
    state: &AuthState,
    tx: &mut Transaction<'_, Postgres>,
    sid: Uuid,
    account: Account,
    audience: &str,
    token: &str,
    max_age: i64,
) -> ApiResult<Response> {
    let now = Utc::now().timestamp();
    let claims = Claims {
        iss: state.public_origin.clone(),
        sub: account.id,
        sid,
        aud: audience.into(),
        kind: account.kind.clone(),
        name: account.name.clone(),
        flag: account.flag.clone(),
        iat: now,
        exp: now + ACCESS_TTL,
        kv: 1,
    };
    let mut response = Json(SessionResponse {
        access_token: crate::keys::sign_access(state, tx, &claims).await?,
        expires_at: claims.exp,
        account,
    })
    .into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        cookie_header(REFRESH_COOKIE, token, max_age)?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

pub fn jwks_value(state: &AuthState) -> Value {
    state.keys.jwks()
}
pub async fn live_jwks(state: &AuthState) -> ApiResult<Value> {
    state.synchronize_keys().await?;
    Ok(jwks_value(state))
}
async fn jwks(State(state): State<AuthState>) -> ApiResult<Json<Value>> {
    Ok(Json(live_jwks(&state).await?))
}

async fn methods(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(_): Json<Value>,
) -> ApiResult<Json<Value>> {
    class_a(&state, &headers)?;
    let (_, account) = current_session(&state, &headers).await?;
    let oauth = sqlx::query(
        "SELECT provider,subject FROM oauth_identities WHERE account_id=$1 ORDER BY provider",
    )
    .bind(account.id)
    .fetch_all(&state.db)
    .await?
    .iter()
    .map(|row| {
        json!({"provider":row.get::<String,_>("provider"),
            "subject":row.get::<String,_>("subject")})
    })
    .collect::<Vec<_>>();
    let passkeys = sqlx::query(
        "SELECT cred_id,label,created_at,last_used_at FROM passkeys WHERE account_id=$1 ORDER BY created_at",
    )
    .bind(account.id)
    .fetch_all(&state.db)
    .await?
    .iter()
    .map(|row| {
        json!({
            "id":URL_SAFE_NO_PAD.encode(row.get::<Vec<u8>,_>("cred_id")),
            "label":row.get::<String,_>("label"),
            "created_at":row.get::<DateTime<Utc>,_>("created_at"),
            "last_used_at":row.get::<Option<DateTime<Utc>>,_>("last_used_at")
        })
    })
    .collect::<Vec<_>>();
    let methods = oauth
        .iter()
        .chain(passkeys.iter())
        .cloned()
        .collect::<Vec<_>>();
    Ok(Json(
        json!({"methods":methods,"oauth":oauth,"passkeys":passkeys}),
    ))
}

async fn ensure(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SessionRequest>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    audience(&state, &body)?;
    let ip = client_ip(&state, peer, &headers)?;
    if let Some(token) = cookie(&headers, REFRESH_COOKIE) {
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM refresh_tokens r JOIN sessions s ON s.id=r.session_id
             WHERE r.token_hash=$1 AND s.revoked_at IS NULL AND s.expires_at>now())",
        )
        .bind(hash(token))
        .fetch_one(&state.db)
        .await?;
        if live {
            return rotate_session(&state, &headers, &body).await;
        }
    }
    let mut tx = state.db.begin().await?;
    crate::keys::lock(&mut tx).await?;
    let account = create_limited_guest(&mut tx, &state, ip).await?;
    let (sid, token, age) =
        create_session(&mut tx, &account, &state.keys.current_kid, None).await?;
    let response = session_response(
        &state,
        &mut tx,
        sid,
        account,
        audience(&state, &body)?,
        &token,
        age,
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}

/// Count successful guest creation, including logout replacements, across replicas.
async fn create_limited_guest(
    tx: &mut Transaction<'_, Postgres>,
    state: &AuthState,
    ip: IpAddr,
) -> ApiResult<Account> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&state.rotate_key).map_err(|_| internal())?;
    mac.update(b"accounts:guest-rate:v1\0");
    mac.update(canonical_ip(ip).to_string().as_bytes());
    let subject = mac.finalize().into_bytes().to_vec();
    let count: Option<i32> = sqlx::query_scalar(
        "INSERT INTO rate_limits(bucket,subject,window_at,count)
         VALUES('guest_creation',$1,date_trunc('hour',clock_timestamp()),1)
         ON CONFLICT(bucket,subject,window_at) DO UPDATE SET count=rate_limits.count+1
         WHERE rate_limits.count<10 RETURNING count",
    )
    .bind(subject)
    .fetch_optional(&mut **tx)
    .await?;
    if count.is_none() {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "guest_creation_limit".into(),
        ));
    }
    create_guest(tx).await
}

async fn refresh(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<SessionRequest>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    rotate_session(&state, &headers, &body).await
}

async fn rotate_session(
    state: &AuthState,
    headers: &HeaderMap,
    body: &SessionRequest,
) -> ApiResult<Response> {
    let aud = audience(state, body)?;
    let token = cookie(headers, REFRESH_COOKIE).ok_or_else(unauthorized)?;
    if URL_SAFE_NO_PAD
        .decode(&token)
        .map_or(true, |v| v.len() != 32)
    {
        return Err(unauthorized());
    }
    let token_hash = hash(&token);
    let mut tx = state.db.begin().await?;
    crate::keys::lock(&mut tx).await?;
    let sid: Uuid = sqlx::query_scalar("SELECT session_id FROM refresh_tokens WHERE token_hash=$1")
        .bind(&token_hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(unauthorized)?;
    // Lock the family first, then re-read the generation under READ COMMITTED.
    // Locking a joined token row alone can observe a pre-lock snapshot during a race.
    let session = sqlx::query(
        "SELECT account_id,family_id,revoked_at,expires_at FROM sessions WHERE id=$1 FOR UPDATE",
    )
    .bind(sid)
    .fetch_one(&mut *tx)
    .await?;
    if session
        .get::<Option<DateTime<Utc>>, _>("revoked_at")
        .is_some()
        || session.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
    {
        return Err(unauthorized());
    }
    let row = sqlx::query(
        "SELECT generation,rotated_at,created_at FROM refresh_tokens WHERE token_hash=$1",
    )
    .bind(&token_hash)
    .fetch_one(&mut *tx)
    .await?;
    let generation: i32 = row.get("generation");
    let next_generation = generation.checked_add(1).ok_or_else(internal)?;
    let next_row =
        sqlx::query("SELECT rotated_at FROM refresh_tokens WHERE session_id=$1 AND generation=$2")
            .bind(sid)
            .bind(next_generation)
            .fetch_optional(&mut *tx)
            .await?;
    let next_rotated = next_row
        .as_ref()
        .is_some_and(|r| r.get::<Option<DateTime<Utc>>, _>("rotated_at").is_some());
    let action = rotation(row.get("rotated_at"), next_rotated, Utc::now());
    if action == Rotation::Reuse {
        revoke(&mut tx, sid).await?;
        tx.commit().await?;
        return Err(unauthorized());
    }
    if action == Rotation::Stale {
        return Err(conflict("stale_refresh"));
    }
    if action == Rotation::Retry && next_row.is_none() {
        return Err(internal());
    }
    let account = sqlx::query_as::<_, Account>(
        "SELECT id,name::text,kind,flag FROM accounts WHERE id=$1 AND status='active' AND kind IN ('guest','full')")
        .bind(session.get::<Uuid, _>("account_id")).fetch_optional(&mut *tx).await?.ok_or_else(unauthorized)?;
    let next = successor(
        &state.rotate_key,
        &token,
        session.get("family_id"),
        next_generation,
    );
    let keep = body.unlocked && unlocked_keeps_token(&action, row.get("created_at"), Utc::now());
    let set_cookie = !body.unlocked || (action == Rotation::Rotate && !keep);
    if action == Rotation::Rotate && !keep {
        sqlx::query("UPDATE refresh_tokens SET rotated_at=now() WHERE token_hash=$1")
            .bind(token_hash)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO refresh_tokens(token_hash,session_id,generation) VALUES($1,$2,$3)",
        )
        .bind(hash(&next))
        .bind(sid)
        .bind(next_generation)
        .execute(&mut *tx)
        .await?;
    }
    let age = lifetime(&account.kind);
    sqlx::query("UPDATE sessions SET expires_at=now()+make_interval(secs=>$2),last_used_at=now(),signing_kid=$3 WHERE id=$1")
        .bind(sid).bind(age as f64).bind(&state.keys.current_kid).execute(&mut *tx).await?;
    let mut response = session_response(state, &mut tx, sid, account, aud, &next, age).await?;
    if !set_cookie {
        response.headers_mut().remove(header::SET_COOKIE);
    }
    tx.commit().await?;
    Ok(response)
}

async fn logout(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SessionRequest>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    let aud = audience(&state, &body)?;
    let ip = client_ip(&state, peer, &headers)?;
    let (sid, _) = current_session(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    crate::keys::lock(&mut tx).await?;
    revoke(&mut tx, sid).await?;
    let guest = match create_limited_guest(&mut tx, &state, ip).await {
        Ok(guest) => guest,
        Err(error) if error.0 == StatusCode::TOO_MANY_REQUESTS => {
            // Exhausting the replacement-guest budget must not prevent logout.
            tx.commit().await?;
            let mut response = error.into_response();
            response
                .headers_mut()
                .insert(header::SET_COOKIE, cookie_header(REFRESH_COOKIE, "", 0)?);
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Ok(response);
        }
        Err(error) => return Err(error),
    };
    let (sid, token, age) = create_session(&mut tx, &guest, &state.keys.current_kid, None).await?;
    let response = session_response(&state, &mut tx, sid, guest, aud, &token, age).await?;
    tx.commit().await?;
    Ok(response)
}

async fn revoke_all(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(_): Json<Value>,
) -> ApiResult<StatusCode> {
    class_a(&state, &headers)?;
    let (_, account) = current_session(&state, &headers).await?;
    let mut tx = state.db.begin().await?;
    let sessions: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM sessions WHERE account_id=$1 AND revoked_at IS NULL FOR UPDATE",
    )
    .bind(account.id)
    .fetch_all(&mut *tx)
    .await?;
    for sid in sessions {
        revoke(&mut tx, sid).await?;
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unlink(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Path((provider, subject)): Path<(String, String)>,
    Json(_): Json<Value>,
) -> ApiResult<StatusCode> {
    class_a(&state, &headers)?;
    let (sid, account) = current_session(&state, &headers).await?;
    require_reauth(&state, sid, false).await?;
    let mut tx = state.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id=$1 FOR UPDATE")
        .bind(account.id)
        .execute(&mut *tx)
        .await?;
    lock_session(&mut tx, sid, account.id, true).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM passkeys WHERE account_id=$1)
        +(SELECT count(*) FROM oauth_identities WHERE account_id=$1)",
    )
    .bind(account.id)
    .fetch_one(&mut *tx)
    .await?;
    if account.kind != "full" || count <= 1 {
        return Err(conflict("last_login_method"));
    }
    let deleted = sqlx::query(
        "DELETE FROM oauth_identities WHERE provider=$1 AND subject=$2 AND account_id=$3",
    )
    .bind(&provider)
    .bind(subject)
    .bind(account.id)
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
        serde_json::json!({"method":provider}),
    )
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ed25519_dalek::pkcs8::EncodePrivateKey;

    pub fn state(pool: PgPool) -> AuthState {
        let key = SigningKey::generate(&mut rand::rngs::OsRng);
        let pem = key.to_pkcs8_pem(Default::default()).unwrap();
        let state = AuthState::new(
            pool,
            "https://accounts.danteb.com".into(),
            HashMap::from([("https://game.danteb.com".into(), "game".into())]),
            "current".into(),
            pem.as_bytes().to_vec(),
            None,
            vec![7; 32],
            HashMap::new(),
        )
        .unwrap();
        state.keys.install(
            state
                .keys
                .material
                .iter()
                .map(|material| crate::keys::KeyRecord {
                    kid: material.kid.clone(),
                    public_key: material.public_key.clone(),
                    state: "current".into(),
                    published_at: Utc::now(),
                    activated_at: Some(Utc::now()),
                    retire_at: None,
                    removed_at: None,
                    slot: Some("current".into()),
                })
                .collect(),
        );
        state
    }

    #[test]
    fn trusted_proxy_config_is_exact_and_canonical() {
        let proxies = parse_trusted_proxies(" 10.0.0.2, 2001:db8::2, ::ffff:10.0.0.2 ").unwrap();
        assert_eq!(proxies.len(), 2);
        assert!(proxies.contains(&"10.0.0.2".parse().unwrap()));
        assert!(proxies.contains(&"2001:db8::2".parse().unwrap()));
        assert!(parse_trusted_proxies(" ").unwrap().is_empty());
        for invalid in [
            "10.0.0.0/8",
            "*",
            "proxy.internal",
            "10.0.0.2:443",
            "[2001:db8::2]",
            "10.0.0.2,",
            "10.0.0.2,,10.0.0.3",
            "unknown",
        ] {
            assert!(parse_trusted_proxies(invalid).is_err(), "{invalid}");
        }
    }

    #[tokio::test]
    async fn untrusted_socket_peer_cannot_spoof_forwarded_ip() {
        let mut state =
            state(PgPool::connect_lazy("postgres://unused:unused@localhost/unused").unwrap());
        let peer: SocketAddr = "10.0.0.20:1234".parse().unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", HeaderValue::from_static("198.51.100.1"));
        assert_eq!(client_ip(&state, peer, &headers).unwrap(), peer.ip());
        state.trusted_proxies = parse_trusted_proxies("10.0.0.2").unwrap();
        assert_eq!(client_ip(&state, peer, &headers).unwrap(), peer.ip());
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("malformed, ,unknown"),
        );
        assert_eq!(client_ip(&state, peer, &headers).unwrap(), peer.ip());
    }

    #[tokio::test]
    async fn proxy_chain_uses_rightmost_untrusted_hop() {
        let mut state =
            state(PgPool::connect_lazy("postgres://unused:unused@localhost/unused").unwrap());
        state.trusted_proxies = parse_trusted_proxies("10.0.0.2,10.0.0.3,2001:db8::2").unwrap();
        let peer: SocketAddr = "10.0.0.2:1234".parse().unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(client_ip(&state, peer, &headers).unwrap(), peer.ip());
        for (chain, expected) in [
            ("198.51.100.1, 203.0.113.20, 10.0.0.3", "203.0.113.20"),
            ("198.51.100.1, 10.0.0.3", "198.51.100.1"),
            ("2001:db8::100, 2001:db8::2, 10.0.0.3", "2001:db8::100"),
            ("::ffff:198.51.100.1, ::ffff:10.0.0.3", "198.51.100.1"),
        ] {
            headers.insert("x-forwarded-for", HeaderValue::from_str(chain).unwrap());
            assert_eq!(
                client_ip(&state, peer, &headers).unwrap(),
                expected.parse::<IpAddr>().unwrap()
            );
        }
        let mapped: SocketAddr = "[::ffff:10.0.0.2]:1234".parse().unwrap();
        assert_eq!(
            client_ip(&state, mapped, &headers).unwrap(),
            "198.51.100.1".parse::<IpAddr>().unwrap()
        );
    }

    #[tokio::test]
    async fn trusted_peer_malformed_forwarded_chain_fails_closed() {
        let mut state =
            state(PgPool::connect_lazy("postgres://unused:unused@localhost/unused").unwrap());
        state.trusted_proxies = parse_trusted_proxies("10.0.0.2,10.0.0.3").unwrap();
        let peer: SocketAddr = "10.0.0.2:1234".parse().unwrap();
        for chain in [
            "",
            " ",
            "unknown",
            "198.51.100.1,",
            ",198.51.100.1",
            "198.51.100.1,,10.0.0.3",
            "garbage,198.51.100.1,10.0.0.3",
            "198.51.100.1:1234",
            "\"198.51.100.1\"",
            "[2001:db8::1]",
            "fe80::1%eth0",
            "10.0.0.2,10.0.0.3",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", HeaderValue::from_str(chain).unwrap());
            assert_eq!(
                client_ip(&state, peer, &headers).unwrap_err().0,
                StatusCode::BAD_REQUEST,
                "{chain}"
            );
        }
        let mut duplicate = HeaderMap::new();
        duplicate.append("x-forwarded-for", HeaderValue::from_static("198.51.100.1"));
        duplicate.append("x-forwarded-for", HeaderValue::from_static("203.0.113.1"));
        assert!(client_ip(&state, peer, &duplicate).is_err());
        let mut bytes = HeaderMap::new();
        bytes.insert("x-forwarded-for", HeaderValue::from_bytes(&[255]).unwrap());
        assert!(client_ip(&state, peer, &bytes).is_err());
        let mut excessive = HeaderMap::new();
        excessive.insert(
            "x-forwarded-for",
            HeaderValue::from_str(&vec!["198.51.100.1"; 33].join(",")).unwrap(),
        );
        assert!(client_ip(&state, peer, &excessive).is_err());
        excessive.insert(
            "x-forwarded-for",
            HeaderValue::from_str(&format!("{}198.51.100.1", " ".repeat(4096))).unwrap(),
        );
        assert!(client_ip(&state, peer, &excessive).is_err());
    }

    #[test]
    fn rotation_adversarial_schedule() {
        let now = Utc::now();
        assert_eq!(rotation(None, false, now), Rotation::Rotate);
        assert_eq!(
            rotation(Some(now - Duration::seconds(1)), false, now),
            Rotation::Retry
        );
        assert_eq!(
            rotation(Some(now - Duration::seconds(1)), true, now),
            Rotation::Stale
        );
        assert_eq!(
            rotation(Some(now - Duration::seconds(30)), true, now),
            Rotation::Stale
        );
        assert_eq!(
            rotation(Some(now - Duration::seconds(31)), true, now),
            Rotation::Reuse
        );
    }
    #[test]
    fn successor_is_deterministic_and_family_generation_bound() {
        let family = Uuid::new_v4();
        let key = [42; 32];
        let first = successor(&key, "token", family, 1);
        assert_eq!(first, successor(&key, "token", family, 1));
        assert_ne!(first, successor(&key, "token", family, 2));
        assert_ne!(first, successor(&key, "token", Uuid::new_v4(), 1));
        assert_ne!(first, successor(&[43; 32], "token", family, 1));
    }
    #[test]
    fn duplicate_cookie_is_rejected() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("__Host-acct_rt=a; __Host-acct_rt=b"),
        );
        assert!(cookie(&headers, REFRESH_COOKIE).is_none());
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("unrelated; __Host-acct_rt=valid; other=value"),
        );
        assert_eq!(cookie(&headers, REFRESH_COOKIE).as_deref(), Some("valid"));
    }

    #[tokio::test]
    async fn csrf_requires_exact_origin_and_json() {
        let state =
            state(PgPool::connect_lazy("postgres://unused:unused@localhost/unused").unwrap());
        let mut headers = HeaderMap::new();
        assert_eq!(
            class_a(&state, &headers).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://game.danteb.com"),
        );
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        assert_eq!(
            class_a(&state, &headers).unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://accounts.danteb.com"),
        );
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert_eq!(
            class_a(&state, &headers).unwrap_err().0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(class_a(&state, &headers).is_ok());
        assert!(
            audience(
                &state,
                &SessionRequest {
                    embedder_origin: "https://evil.example".into(),
                    scope: Scope::Accounts,
                    unlocked: false,
                }
            )
            .is_err()
        );
        assert_eq!(
            audience(
                &state,
                &SessionRequest {
                    embedder_origin: "https://game.danteb.com".into(),
                    scope: Scope::Game,
                    unlocked: false,
                }
            )
            .unwrap(),
            "game"
        );
    }

    #[tokio::test]
    async fn eddsa_tokens_bind_issuer_audience_and_key() {
        let state =
            state(PgPool::connect_lazy("postgres://unused:unused@localhost/unused").unwrap());
        let now = Utc::now().timestamp();
        let claims = Claims {
            iss: state.public_origin.clone(),
            sub: Uuid::new_v4(),
            sid: Uuid::new_v4(),
            aud: "accounts".into(),
            kind: "full".into(),
            name: "test".into(),
            flag: None,
            iat: now,
            exp: now + ACCESS_TTL,
            kv: 1,
        };
        let token = state.keys.sign(&claims).unwrap();
        assert_eq!(
            state
                .keys
                .verify(&token, &state.public_origin, "accounts")
                .unwrap()
                .sub,
            claims.sub
        );
        assert!(
            state
                .keys
                .verify(&token, &state.public_origin, "game")
                .is_err()
        );
        assert!(
            state
                .keys
                .verify(&token, "https://evil.example", "accounts")
                .is_err()
        );
        let mut expired = claims.clone();
        expired.iat = now - 700;
        expired.exp = now - 100;
        assert!(
            state
                .keys
                .verify(
                    &state.keys.sign(&expired).unwrap(),
                    &state.public_origin,
                    "accounts"
                )
                .is_err()
        );
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some("unknown".into());
        let unknown = jsonwebtoken::encode(&header, &claims, &state.keys.encoding).unwrap();
        assert!(
            state
                .keys
                .verify(&unknown, &state.public_origin, "accounts")
                .is_err()
        );
        assert_eq!(state.keys.jwks()["keys"][0]["crv"], "Ed25519");
    }

    fn refresh_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("{REFRESH_COOKIE}={token}")).unwrap(),
        );
        headers
    }
    fn response_token(response: &Response) -> String {
        response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .split_once('=')
            .unwrap()
            .1
            .to_owned()
    }

    async fn guest_request(
        app: Router,
        path: &str,
        peer: SocketAddr,
        forwarded: Option<&str>,
        token: Option<&str>,
    ) -> Response {
        use tower::ServiceExt;
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(path)
            .header(header::ORIGIN, "https://accounts.danteb.com")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(forwarded) = forwarded {
            request = request.header("x-forwarded-for", forwarded);
        }
        if let Some(token) = token {
            request = request.header(header::COOKIE, format!("{REFRESH_COOKIE}={token}"));
        }
        let mut request = request
            .body(axum::body::Body::from(
                r#"{"embedder_origin":"https://game.danteb.com","scope":"game"}"#,
            ))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        app.oneshot(request).await.unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_guest_cap_separates_proxy_clients_and_still_allows_logout(pool: PgPool) {
        let mut state = state(pool);
        state.trusted_proxies = parse_trusted_proxies("10.0.0.2").unwrap();
        state.initialize_keys().await.unwrap();
        let app = router(state.clone());
        let peer = "10.0.0.2:1234".parse().unwrap();
        let mut token = None;
        for _ in 0..10 {
            let response = guest_request(
                app.clone(),
                "/v1/session/ensure",
                peer,
                Some("198.51.100.10"),
                None,
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            token.get_or_insert_with(|| response_token(&response));
        }
        let response = guest_request(
            app.clone(),
            "/v1/session/ensure",
            peer,
            Some("203.0.113.99,198.51.100.10"),
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        let other_client = guest_request(
            app.clone(),
            "/v1/session/ensure",
            peer,
            Some("198.51.100.20"),
            None,
        )
        .await;
        assert_eq!(other_client.status(), StatusCode::OK);
        let existing = guest_request(
            app.clone(),
            "/v1/session/ensure",
            peer,
            Some("198.51.100.10"),
            token.as_deref(),
        )
        .await;
        assert_eq!(existing.status(), StatusCode::OK);
        let token = response_token(&existing);
        let logout = guest_request(
            app.clone(),
            "/v1/session/logout",
            peer,
            Some("198.51.100.10"),
            Some(&token),
        )
        .await;
        assert_eq!(logout.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            logout.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert!(
            current_session(&state, &refresh_headers(&token))
                .await
                .is_err()
        );
        let existing = guest_request(
            app.clone(),
            "/v1/session/ensure",
            peer,
            Some("198.51.100.10"),
            Some(&token),
        )
        .await;
        assert_eq!(existing.status(), StatusCode::TOO_MANY_REQUESTS);
        let malformed = guest_request(
            app,
            "/v1/session/ensure",
            peer,
            Some("bad,198.51.100.20"),
            None,
        )
        .await;
        assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_guest_cap_is_atomic_and_ignores_untrusted_spoofing(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let app = router(state);
        let peer = "203.0.113.10:1234".parse().unwrap();
        let mut jobs = tokio::task::JoinSet::new();
        for index in 1..=11 {
            let app = app.clone();
            jobs.spawn(async move {
                let spoofed = format!("198.51.100.{index}");
                guest_request(app, "/v1/session/ensure", peer, Some(&spoofed), None)
                    .await
                    .status()
            });
        }
        let mut accepted = 0;
        let mut limited = 0;
        while let Some(result) = jobs.join_next().await {
            match result.unwrap() {
                StatusCode::OK => accepted += 1,
                StatusCode::TOO_MANY_REQUESTS => limited += 1,
                status => panic!("unexpected status: {status}"),
            }
        }
        assert_eq!((accepted, limited), (10, 1));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_refresh_retry_stale_and_reuse(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let account = create_guest(&mut tx).await.unwrap();
        let (sid, t0, _) = create_session(&mut tx, &account, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let body = SessionRequest {
            embedder_origin: "https://game.danteb.com".into(),
            scope: Scope::Game,
            unlocked: false,
        };
        let t1 = response_token(
            &rotate_session(&state, &refresh_headers(&t0), &body)
                .await
                .unwrap(),
        );
        let retry = response_token(
            &rotate_session(&state, &refresh_headers(&t0), &body)
                .await
                .unwrap(),
        );
        assert_eq!(t1, retry);
        let t2 = response_token(
            &rotate_session(&state, &refresh_headers(&t1), &body)
                .await
                .unwrap(),
        );
        assert_ne!(t1, t2);
        let stale = rotate_session(&state, &refresh_headers(&t0), &body)
            .await
            .unwrap_err();
        assert_eq!(
            (stale.0, stale.1.as_str()),
            (StatusCode::CONFLICT, "stale_refresh")
        );
        let revoked: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT revoked_at FROM sessions WHERE id=$1")
                .bind(sid)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert!(revoked.is_none());
        sqlx::query(
            "UPDATE refresh_tokens SET rotated_at=now()-interval '31 seconds' WHERE token_hash=$1",
        )
        .bind(hash(&t0))
        .execute(&state.db)
        .await
        .unwrap();
        assert_eq!(
            rotate_session(&state, &refresh_headers(&t0), &body)
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        let denylisted: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM revocations WHERE kind='sid' AND subject=$1 AND until>now())")
            .bind(sid.to_string()).fetch_one(&state.db).await.unwrap();
        assert!(denylisted);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_concurrent_refresh_is_one_successor(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let account = create_guest(&mut tx).await.unwrap();
        let (sid, token, _) = create_session(&mut tx, &account, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let request = SessionRequest {
            embedder_origin: "https://game.danteb.com".into(),
            scope: Scope::Accounts,
            unlocked: false,
        };
        let headers = refresh_headers(&token);
        let (a, b) = tokio::join!(
            rotate_session(&state, &headers, &request),
            rotate_session(&state, &headers, &request)
        );
        assert_eq!(response_token(&a.unwrap()), response_token(&b.unwrap()));
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM refresh_tokens WHERE session_id=$1")
                .bind(sid)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(count, 2);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_unlocked_refresh_leaves_a_recent_cookie_alone(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let mut tx = state.db.begin().await.unwrap();
        let account = create_guest(&mut tx).await.unwrap();
        let (sid, t0, _) = create_session(&mut tx, &account, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let locked = SessionRequest {
            embedder_origin: "https://game.danteb.com".into(),
            scope: Scope::Game,
            unlocked: false,
        };
        let unlocked = SessionRequest {
            embedder_origin: "https://game.danteb.com".into(),
            scope: Scope::Game,
            unlocked: true,
        };
        let sets_cookie = |response: &Response| response.headers().contains_key(header::SET_COOKIE);

        // Any number of games, in any order, for longer than the grace period.
        for _ in 0..3 {
            let response = rotate_session(&state, &refresh_headers(&t0), &unlocked)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!sets_cookie(&response));
        }

        // A page with the lock replaces it meanwhile: the old one works for the grace period.
        let t1 = response_token(
            &rotate_session(&state, &refresh_headers(&t0), &locked)
                .await
                .unwrap(),
        );
        assert_ne!(t0, t1);
        let late = rotate_session(&state, &refresh_headers(&t0), &unlocked)
            .await
            .unwrap();
        assert!(!sets_cookie(&late));

        // An old one is replaced once, even by two games at the same moment.
        sqlx::query(
            "UPDATE refresh_tokens SET created_at=now()-interval '25 hours' WHERE token_hash=$1",
        )
        .bind(hash(&t1))
        .execute(&state.db)
        .await
        .unwrap();
        let headers = refresh_headers(&t1);
        let (a, b) = tokio::join!(
            rotate_session(&state, &headers, &unlocked),
            rotate_session(&state, &headers, &unlocked)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(sets_cookie(&a) as u8 + sets_cookie(&b) as u8, 1);
        let t2 = response_token(if sets_cookie(&a) { &a } else { &b });
        assert_ne!(t1, t2);
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM refresh_tokens WHERE session_id=$1")
                .bind(sid)
                .fetch_one(&state.db)
                .await
                .unwrap();
        assert_eq!(count, 3);

        // A replaced one is still treated as stolen after the grace period.
        sqlx::query(
            "UPDATE refresh_tokens SET rotated_at=now()-interval '31 seconds' WHERE token_hash=$1",
        )
        .bind(hash(&t1))
        .execute(&state.db)
        .await
        .unwrap();
        assert_eq!(
            rotate_session(&state, &refresh_headers(&t1), &unlocked)
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert!(
            rotate_session(&state, &refresh_headers(&t2), &unlocked)
                .await
                .is_err()
        );
    }
}
