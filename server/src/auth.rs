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

#[derive(Clone)]
pub struct AuthState {
    pub db: PgPool,
    pub public_origin: String,
    /// The passkey host. A passkey made for another host cannot be used here.
    pub rp_id: String,
    pub games: HashSet<String>,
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
        games: HashSet<String>,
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
        games: HashSet<String>,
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
            rp_id: rp_id.to_owned(),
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
    /// The registry id of the game asking. Accounts pages leave it out.
    pub game: Option<String>,
    pub scope: Scope,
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
        .route("/v1/session/guest", post(guest))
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
        .merge(crate::recovery::router())
        .with_state(state)
}

/// Class A requires the site's own origin and never uses same-site cookies as CSRF proof.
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

pub fn audience<'a>(state: &'a AuthState, request: &SessionRequest) -> ApiResult<&'a str> {
    let game = match &request.game {
        Some(id) => Some(state.games.get(id).ok_or_else(|| bad("unknown_game"))?),
        None => None,
    };
    match request.scope {
        Scope::Game => game.map(String::as_str).ok_or_else(|| bad("unknown_game")),
        Scope::Accounts => Ok("accounts"),
    }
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
        "SELECT cred_id,label,created_at,last_used_at FROM passkeys WHERE account_id=$1 AND rp_id=$2 ORDER BY created_at",
    )
    .bind(account.id)
    .bind(&state.rp_id)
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

/// The visitor has no account and stays that way until they choose one. An unusable
/// cookie is left alone: clearing it could undo a sign-in finishing in another tab.
fn signed_out() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"account":null})),
    )
        .into_response()
}

/// The browser's live session, if it has one.
async fn resume_session(
    state: &AuthState,
    headers: &HeaderMap,
    body: &SessionRequest,
) -> ApiResult<Option<Response>> {
    match rotate_session(state, headers, body).await {
        Ok(response) => Ok(Some(response)),
        Err(error) if error.0 == StatusCode::UNAUTHORIZED => Ok(None),
        Err(error) => Err(error),
    }
}

/// Never creates an account, so opening a page cannot leave someone in a new guest.
async fn ensure(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(body): Json<SessionRequest>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    Ok(resume_session(&state, &headers, &body)
        .await?
        .unwrap_or_else(signed_out))
}

/// Only for a button that says it makes a guest.
async fn guest(
    State(state): State<AuthState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<SessionRequest>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    let aud = audience(&state, &body)?;
    let ip = client_ip(&state, peer, &headers)?;
    if let Some(response) = resume_session(&state, &headers, &body).await? {
        return Ok(response);
    }
    let mut tx = state.db.begin().await?;
    crate::keys::lock(&mut tx).await?;
    let account = create_limited_guest(&mut tx, &state, ip).await?;
    let (sid, token, age) =
        create_session(&mut tx, &account, &state.keys.current_kid, None).await?;
    let response = session_response(&state, &mut tx, sid, account, aud, &token, age).await?;
    tx.commit().await?;
    Ok(response)
}

/// Count successful guest creation across replicas.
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
    let row = sqlx::query("SELECT generation,rotated_at FROM refresh_tokens WHERE token_hash=$1")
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
    if action == Rotation::Rotate {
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
    let response = session_response(state, &mut tx, sid, account, aud, &next, age).await?;
    tx.commit().await?;
    Ok(response)
}

async fn logout(
    State(state): State<AuthState>,
    headers: HeaderMap,
    Json(_): Json<Value>,
) -> ApiResult<Response> {
    class_a(&state, &headers)?;
    let mut tx = state.db.begin().await?;
    crate::legacy::revoke_previous_session(&mut tx, &headers).await?;
    tx.commit().await?;
    let mut response = signed_out();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie_header(REFRESH_COOKIE, "", 0)?);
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

/// How many ways the account can sign in on this host.
pub async fn login_methods(
    state: &AuthState,
    tx: &mut Transaction<'_, Postgres>,
    account: Uuid,
) -> ApiResult<i64> {
    Ok(sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM passkeys WHERE account_id=$1 AND rp_id=$2)
        +(SELECT count(*) FROM oauth_identities WHERE account_id=$1)",
    )
    .bind(account)
    .bind(&state.rp_id)
    .fetch_one(&mut **tx)
    .await?)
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
    if account.kind != "full" || login_methods(&state, &mut tx, account.id).await? <= 1 {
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
            "https://games.danteb.com".into(),
            HashSet::from(["game".into(), "other".into()]),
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
            HeaderValue::from_static("https://skyjo.danteb.com"),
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
            HeaderValue::from_static("https://games.danteb.com"),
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
        let request = |game: Option<&str>, scope| SessionRequest {
            game: game.map(str::to_owned),
            scope,
        };
        for (game, scope) in [
            (None, Scope::Game),
            (Some("evil"), Scope::Game),
            (Some("evil"), Scope::Accounts),
            (Some("accounts"), Scope::Game),
        ] {
            assert!(audience(&state, &request(game, scope)).is_err(), "{game:?}");
        }
        for (game, scope, expected) in [
            (Some("game"), Scope::Game, "game"),
            (Some("game"), Scope::Accounts, "accounts"),
            (None, Scope::Accounts, "accounts"),
        ] {
            assert_eq!(audience(&state, &request(game, scope)).unwrap(), expected);
        }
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
            .header(header::ORIGIN, "https://games.danteb.com")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(forwarded) = forwarded {
            request = request.header("x-forwarded-for", forwarded);
        }
        if let Some(token) = token {
            request = request.header(header::COOKIE, format!("{REFRESH_COOKIE}={token}"));
        }
        let mut request = request
            .body(axum::body::Body::from(r#"{"game":"game","scope":"game"}"#))
            .unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        app.oneshot(request).await.unwrap()
    }

    async fn body(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
    async fn accounts(state: &AuthState) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM accounts")
            .fetch_one(&state.db)
            .await
            .unwrap()
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn only_the_guest_button_creates_an_account(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let app = router(state.clone());
        let peer = "203.0.113.10:1234".parse().unwrap();
        let call = |path: &'static str, token| guest_request(app.clone(), path, peer, None, token);
        let gone = random_token();
        for token in [None, Some("not-a-token"), Some(gone.as_str())] {
            for path in ["/v1/session/ensure", "/v1/session/logout"] {
                let response = call(path, token).await;
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
                assert_eq!(
                    response.headers().contains_key(header::SET_COOKIE),
                    path.ends_with("logout")
                );
                assert_eq!(body(response).await, json!({"account":null}));
            }
            assert_eq!(
                call("/v1/session/refresh", token).await.status(),
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(accounts(&state).await, 0);

        let created = call("/v1/session/guest", None).await;
        assert_eq!(created.status(), StatusCode::OK);
        let first = response_token(&created);
        let created = body(created).await;
        assert_eq!(created["account"]["kind"], "guest");
        // Pressing it again, or opening another page, keeps the same guest.
        let again = call("/v1/session/guest", Some(&first)).await;
        let second = response_token(&again);
        assert_eq!(body(again).await["account"], created["account"]);
        let resumed = call("/v1/session/ensure", Some(&second)).await;
        let third = response_token(&resumed);
        assert_eq!(body(resumed).await["account"], created["account"]);
        assert_eq!(accounts(&state).await, 1);

        // Signing out works with a cookie another tab has just replaced.
        let response = call("/v1/session/logout", Some(&second)).await;
        assert!(
            response.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .contains("Max-Age=0")
        );
        assert_eq!(body(response).await, json!({"account":null}));
        for token in [&second, &third] {
            let response = call("/v1/session/ensure", Some(token)).await;
            assert_eq!(body(response).await, json!({"account":null}));
        }
        assert_eq!(accounts(&state).await, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn session_changes_need_the_exact_origin_json_and_a_known_game(pool: PgPool) {
        use tower::ServiceExt;
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let valid = r#"{"game":"game","scope":"game"}"#;
        let own = state.public_origin.as_str();
        for path in ["ensure", "guest", "logout", "refresh"] {
            for (origin, media, content, expected) in [
                (None, "application/json", valid, StatusCode::FORBIDDEN),
                (
                    Some("null"),
                    "application/json",
                    valid,
                    StatusCode::FORBIDDEN,
                ),
                (
                    Some("https://games.danteb.com.evil.example"),
                    "application/json",
                    valid,
                    StatusCode::FORBIDDEN,
                ),
                (
                    Some("https://skyjo.danteb.com"),
                    "application/json",
                    valid,
                    StatusCode::FORBIDDEN,
                ),
                (
                    Some(own),
                    "text/plain",
                    valid,
                    StatusCode::UNSUPPORTED_MEDIA_TYPE,
                ),
                (
                    Some(own),
                    "application/json",
                    r#"{"game":"unknown","scope":"game"}"#,
                    StatusCode::BAD_REQUEST,
                ),
                (
                    Some(own),
                    "application/json",
                    r#"{"embedder_origin":"https://games.danteb.com","scope":"game"}"#,
                    StatusCode::UNPROCESSABLE_ENTITY,
                ),
            ] {
                if path == "logout" && origin == Some(own) && media == "application/json" {
                    continue;
                }
                let mut request = axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/v1/session/{path}"))
                    .header(header::CONTENT_TYPE, media)
                    .extension(ConnectInfo(
                        "203.0.113.1:1234".parse::<SocketAddr>().unwrap(),
                    ));
                if let Some(origin) = origin {
                    request = request.header(header::ORIGIN, origin);
                }
                let response = router(state.clone())
                    .oneshot(request.body(axum::body::Body::from(content)).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected, "{path} {origin:?} {content}");
            }
        }
        assert_eq!(accounts(&state).await, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn a_game_token_is_only_good_for_that_game(pool: PgPool) {
        let state = state(pool);
        state.initialize_keys().await.unwrap();
        let peer = "203.0.113.10:1234".parse().unwrap();
        let response =
            guest_request(router(state.clone()), "/v1/session/guest", peer, None, None).await;
        let token = body(response).await["access_token"]
            .as_str()
            .unwrap()
            .to_owned();
        let verify = |audience| state.keys.verify(&token, &state.public_origin, audience);
        assert_eq!(verify("game").unwrap().aud, "game");
        assert!(verify("other").is_err());
        assert!(verify("accounts").is_err());
        let headers = HeaderMap::from_iter([(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        )]);
        assert!(verify_bearer(&state, &headers).await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn last_method_counts_only_this_hosts_passkeys(pool: PgPool) {
        use tower::ServiceExt;
        let state = state(pool);
        let mut tx = state.db.begin().await.unwrap();
        let mut account = create_guest(&mut tx).await.unwrap();
        sqlx::query("UPDATE accounts SET kind='full' WHERE id=$1")
            .bind(account.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        account.kind = "full".into();
        // The previous release leaves the host out.
        sqlx::query("INSERT INTO passkeys(cred_id,account_id,passkey) VALUES('old',$1,'{}')")
            .bind(account.id)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO passkeys(cred_id,account_id,passkey,rp_id) VALUES('new',$1,'{}',$2)",
        )
        .bind(account.id)
        .bind(&state.rp_id)
        .execute(&mut *tx)
        .await
        .unwrap();
        let (sid, token, _) = create_session(&mut tx, &account, "current", Some("passkey"))
            .await
            .unwrap();
        assert_eq!(login_methods(&state, &mut tx, account.id).await.unwrap(), 1);
        tx.commit().await.unwrap();
        let call = async |method: &str, path: String| {
            router(state.clone())
                .oneshot(
                    axum::http::Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::ORIGIN, &state.public_origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::COOKIE, format!("{REFRESH_COOKIE}={token}"))
                        .body(axum::body::Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap()
        };
        let path = |id: &str| format!("/v1/auth/passkeys/{}", URL_SAFE_NO_PAD.encode(id));
        let listed = body(call("POST", "/v1/auth/methods/list".into()).await).await;
        assert_eq!(listed["passkeys"].as_array().unwrap().len(), 1);
        assert_eq!(listed["passkeys"][0]["id"], URL_SAFE_NO_PAD.encode("new"));
        let last = call("DELETE", path("new")).await;
        assert_eq!(body(last).await["error"], "last_login_method");

        sqlx::query(
            "INSERT INTO oauth_identities(provider,subject,account_id) VALUES('github','1',$1)",
        )
        .bind(account.id)
        .execute(&state.db)
        .await
        .unwrap();
        assert_eq!(
            call("DELETE", path("old")).await.status(),
            StatusCode::NOT_FOUND
        );
        sqlx::query("UPDATE sessions SET reauth_at=now()-interval '6 minutes' WHERE id=$1")
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        for target in [path("new"), "/v1/auth/methods/github/1".into()] {
            let response = call("DELETE", target).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            assert_eq!(body(response).await["error"], "reauth_required");
        }
        sqlx::query("UPDATE sessions SET reauth_at=now() WHERE id=$1")
            .bind(sid)
            .execute(&state.db)
            .await
            .unwrap();
        assert_eq!(
            call("DELETE", path("new")).await.status(),
            StatusCode::NO_CONTENT
        );
        let response = call("DELETE", "/v1/auth/methods/github/1".into()).await;
        assert_eq!(body(response).await["error"], "last_login_method");
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM passkeys WHERE cred_id='old'")
            .fetch_one(&state.db)
            .await
            .unwrap();
        assert_eq!(kept, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_guest_cap_separates_proxy_clients_and_never_blocks_logout(pool: PgPool) {
        let mut state = state(pool);
        state.trusted_proxies = parse_trusted_proxies("10.0.0.2").unwrap();
        state.initialize_keys().await.unwrap();
        let app = router(state.clone());
        let peer = "10.0.0.2:1234".parse().unwrap();
        let call = |path: &'static str, forwarded, token| {
            guest_request(app.clone(), path, peer, Some(forwarded), token)
        };
        let mut token = None;
        for _ in 0..10 {
            let response = call("/v1/session/guest", "198.51.100.10", None).await;
            assert_eq!(response.status(), StatusCode::OK);
            token.get_or_insert_with(|| response_token(&response));
        }
        for (forwarded, expected) in [
            ("203.0.113.99,198.51.100.10", StatusCode::TOO_MANY_REQUESTS),
            ("198.51.100.20", StatusCode::OK),
            ("bad,198.51.100.20", StatusCode::BAD_REQUEST),
        ] {
            let response = call("/v1/session/guest", forwarded, None).await;
            assert_eq!(response.status(), expected, "{forwarded}");
        }
        let existing = call("/v1/session/guest", "198.51.100.10", token.as_deref()).await;
        assert_eq!(existing.status(), StatusCode::OK);
        let token = response_token(&existing);
        let logout = call("/v1/session/logout", "198.51.100.10", Some(&token)).await;
        assert_eq!(logout.status(), StatusCode::OK);
        assert!(
            current_session(&state, &refresh_headers(&token))
                .await
                .is_err()
        );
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
                guest_request(app, "/v1/session/guest", peer, Some(&spoofed), None)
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
            game: Some("game".into()),
            scope: Scope::Game,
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
            game: Some("game".into()),
            scope: Scope::Accounts,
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
}
