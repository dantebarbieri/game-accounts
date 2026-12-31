//! Durable signing-key lifecycle. Private material is loaded only from the two
//! secret slots; PostgreSQL contains public keys, lifecycle state and issuance
//! history, never private signing material.
use std::time::{Duration as StdDuration, Instant};

use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use jsonwebtoken::{Algorithm, Header};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

use crate::{
    auth::{self, AuthState, Claims, SigningKeys},
    error::{ApiError, ApiResult},
};

const KEY_LOCK: i64 = 0x4143_4354_4b45_5953;
pub const PREPUBLISH_SECONDS: i64 = 24 * 60 * 60;
pub const RETIRE_SECONDS: i64 = 15 * 60;
const MAX_CACHE_AGE: StdDuration = StdDuration::from_secs(5);

pub(crate) struct KeyMaterial {
    pub kid: String,
    pub public_key: Vec<u8>,
    pub slot: &'static str,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct KeyRecord {
    pub kid: String,
    pub public_key: Vec<u8>,
    pub state: String,
    pub published_at: DateTime<Utc>,
    pub activated_at: Option<DateTime<Utc>>,
    pub retire_at: Option<DateTime<Utc>>,
    pub removed_at: Option<DateTime<Utc>>,
    pub slot: Option<String>,
}

impl KeyRecord {
    fn visible(&self, now: DateTime<Utc>) -> bool {
        self.removed_at.is_none()
            && match self.state.as_str() {
                "published" | "current" => true,
                "retiring" => self.retire_at.is_some_and(|at| at > now),
                _ => false,
            }
    }
}

#[derive(Default)]
pub(crate) struct RegistrySnapshot {
    pub records: Vec<KeyRecord>,
    pub synchronized_at: Option<Instant>,
}

impl RegistrySnapshot {
    pub fn fresh(&self) -> bool {
        self.synchronized_at
            .is_some_and(|at| at.elapsed() < MAX_CACHE_AGE)
    }

    pub fn public_key(&self, kid: &str) -> Option<&[u8]> {
        if !self.fresh() {
            return None;
        }
        self.records
            .iter()
            .find(|record| record.kid == kid && record.visible(Utc::now()))
            .map(|record| record.public_key.as_slice())
    }

    pub fn jwks(&self) -> Value {
        if !self.fresh() {
            return json!({"keys":[]});
        }
        records_jwks(&self.records)
    }
}

fn records_jwks(records: &[KeyRecord]) -> Value {
    let now = Utc::now();
    json!({"keys":records.iter().filter(|record| record.visible(now)).map(|record|
        json!({"kty":"OKP","crv":"Ed25519","alg":"EdDSA","use":"sig",
            "kid":record.kid,"x":URL_SAFE_NO_PAD.encode(&record.public_key)}))
        .collect::<Vec<_>>()})
}

pub(crate) async fn lock(tx: &mut Transaction<'_, Postgres>) -> ApiResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEY_LOCK)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn records(tx: &mut Transaction<'_, Postgres>) -> ApiResult<Vec<KeyRecord>> {
    Ok(sqlx::query_as::<_, KeyRecord>(
        "SELECT kid,public_key,state,published_at,activated_at,retire_at,removed_at,slot
         FROM signing_keys ORDER BY published_at,kid",
    )
    .fetch_all(&mut **tx)
    .await?)
}

async fn changed(tx: &mut Transaction<'_, Postgres>, removed: &[String]) -> ApiResult<()> {
    sqlx::query("INSERT INTO events(kind,payload) VALUES('KeysChanged',$1)")
        .bind(json!({"removed":removed}))
        .execute(&mut **tx)
        .await?;
    for kid in removed {
        sqlx::query("INSERT INTO revocations(kind,subject,until) VALUES('key',$1,NULL)")
            .bind(kid)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn retire_due(tx: &mut Transaction<'_, Postgres>) -> ApiResult<()> {
    let removed: Vec<String> = sqlx::query_scalar(
        "UPDATE signing_keys SET state='removed',removed_at=clock_timestamp(),slot=NULL
         WHERE state='retiring' AND retire_at<=clock_timestamp() RETURNING kid",
    )
    .fetch_all(&mut **tx)
    .await?;
    if !removed.is_empty() {
        changed(tx, &removed).await?;
    }
    Ok(())
}

fn unavailable() -> ApiError {
    ApiError(
        StatusCode::SERVICE_UNAVAILABLE,
        "signing_key_unavailable".into(),
    )
}

fn check_current(keys: &SigningKeys, records: &[KeyRecord]) -> ApiResult<()> {
    let current = records
        .iter()
        .filter(|record| record.state == "current")
        .collect::<Vec<_>>();
    if current.len() != 1
        || !keys.slots.contains_key(&current[0].kid)
        || current[0].activated_at.is_none()
        || !current[0].visible(Utc::now())
    {
        return Err(unavailable());
    }
    Ok(())
}

/// Register loaded slots and bootstrap only a completely empty registry.
/// The first current key is the sole exception to the 24-hour publication
/// requirement. A restart can never promote a key or resurrect a removed key.
pub async fn initialize(state: &AuthState) -> ApiResult<()> {
    let mut tx = state.db.begin().await?;
    lock(&mut tx).await?;
    let previous = records(&mut tx).await?;
    let bootstrap = previous.is_empty();
    sqlx::query("UPDATE signing_keys SET slot=NULL WHERE slot IS NOT NULL")
        .execute(&mut *tx)
        .await?;
    let mut published = false;
    for material in &state.keys.material {
        if let Some(record) = previous.iter().find(|record| record.kid == material.kid) {
            if record.public_key != material.public_key {
                return Err(auth::conflict("kid_public_key_mismatch"));
            }
            if record.state != "removed" {
                sqlx::query("UPDATE signing_keys SET slot=$2 WHERE kid=$1")
                    .bind(&material.kid)
                    .bind(material.slot)
                    .execute(&mut *tx)
                    .await?;
            }
        } else {
            if previous
                .iter()
                .any(|record| record.public_key == material.public_key)
            {
                return Err(auth::conflict("key_material_already_registered"));
            }
            let current = bootstrap && material.slot == "current";
            sqlx::query(
                "INSERT INTO signing_keys(kid,public_key,state,published_at,activated_at,slot)
                VALUES($1,$2,$3,clock_timestamp(),CASE WHEN $4 THEN clock_timestamp() ELSE NULL END,$5)",
            )
            .bind(&material.kid)
            .bind(&material.public_key)
            .bind(if current { "current" } else { "published" })
            .bind(current)
            .bind(material.slot)
            .execute(&mut *tx)
            .await?;
            published = true;
        }
    }
    retire_due(&mut tx).await?;
    let snapshot = records(&mut tx).await?;
    check_current(&state.keys, &snapshot)?;
    if published {
        changed(&mut tx, &[]).await?;
    }
    if bootstrap {
        // Existing pre-registry sessions only recorded their last signing key.
        // Before this registry existed there was no online key rotation; keep
        // that legacy marker conservatively so upgrades cannot evade revocation.
        sqlx::query("INSERT INTO session_signing_keys(session_id,kid,first_signed_at)
            SELECT s.id,k.kid,s.created_at FROM sessions s JOIN signing_keys k ON k.kid=s.signing_kid
            ON CONFLICT DO NOTHING").execute(&mut *tx).await?;
        sqlx::query("INSERT INTO audit_log(action,target,data) VALUES('keys.bootstrap',$1,$2)")
            .bind(&state.keys.current_kid)
            .bind(json!({"prepublication_exception":"initial empty registry"}))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    state.keys.install(snapshot);
    Ok(())
}

pub async fn synchronize(state: &AuthState) -> ApiResult<()> {
    let result = async {
        let mut tx = state.db.begin().await?;
        lock(&mut tx).await?;
        retire_due(&mut tx).await?;
        let snapshot = records(&mut tx).await?;
        check_current(&state.keys, &snapshot)?;
        tx.commit().await?;
        state.keys.install(snapshot);
        Ok(())
    }
    .await;
    if result.is_err() {
        state.keys.invalidate();
    }
    result
}

#[derive(Debug, Serialize)]
pub struct RotationOutcome {
    pub current_kid: String,
    pub removed: Vec<String>,
    pub revoked_sessions: u64,
    pub jwks: Value,
}

/// Activate the already-registered next slot. Normal activation requires 24
/// hours of publication; an explicit compromised kid bypasses that delay.
/// Lifecycle changes, historical-session revocation and events commit together.
pub async fn rotate_keys(
    db: &PgPool,
    target_kid: &str,
    compromised: Option<&str>,
) -> ApiResult<RotationOutcome> {
    let mut tx = db.begin().await?;
    lock(&mut tx).await?;
    retire_due(&mut tx).await?;
    let before = records(&mut tx).await?;
    let target = before
        .iter()
        .find(|record| record.kid == target_kid)
        .ok_or_else(|| auth::bad("unknown_target_key"))?;
    if compromised == Some(target_kid) {
        return Err(auth::bad("target_key_compromised"));
    }
    if !matches!(target.state.as_str(), "published" | "current")
        || (target.state == "published" && target.slot.as_deref() != Some("next"))
    {
        return Err(auth::conflict("target_not_next_slot"));
    }
    if let Some(kid) = compromised
        && !before.iter().any(|record| record.kid == kid)
    {
        return Err(auth::bad("unknown_compromised_key"));
    }
    let database_now: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *tx)
        .await?;
    if target.state != "current"
        && compromised.is_none()
        && database_now.signed_duration_since(target.published_at)
            < Duration::seconds(PREPUBLISH_SECONDS)
    {
        return Err(auth::conflict("key_not_prepublished_24h"));
    }
    let activation = target.state != "current";
    if activation {
        sqlx::query(
            "UPDATE signing_keys SET state='retiring',retire_at=clock_timestamp()+interval '15 minutes'
            WHERE state='current'",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE signing_keys SET state='current',activated_at=clock_timestamp(),retire_at=NULL
            WHERE kid=$1",
        )
        .bind(target_kid)
        .execute(&mut *tx)
        .await?;
    }
    let mut removed = Vec::new();
    let mut revoked_sessions = 0;
    if let Some(kid) = compromised {
        let updated = sqlx::query(
            "UPDATE signing_keys SET state='removed',removed_at=clock_timestamp(),retire_at=clock_timestamp(),slot=NULL
            WHERE kid=$1 AND state<>'removed'",
        )
        .bind(kid)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 0 {
            removed.push(kid.to_owned());
        }
        // History is not sessions.signing_kid: a session may have received a
        // newer key since its last token under the compromised key.
        let sids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "UPDATE sessions s SET revoked_at=clock_timestamp() WHERE s.revoked_at IS NULL
             AND EXISTS(SELECT 1 FROM session_signing_keys h WHERE h.session_id=s.id AND h.kid=$1)
             RETURNING s.id",
        )
        .bind(kid)
        .fetch_all(&mut *tx)
        .await?;
        revoked_sessions = sids.len() as u64;
        for sid in sids {
            sqlx::query("INSERT INTO revocations(kind,subject,until) VALUES('sid',$1,clock_timestamp()+interval '15 minutes')")
                .bind(sid.to_string()).execute(&mut *tx).await?;
        }
    }
    if activation || !removed.is_empty() || revoked_sessions != 0 {
        changed(&mut tx, &removed).await?;
        sqlx::query("INSERT INTO audit_log(action,target,data) VALUES('keys.rotate',$1,$2)")
            .bind(target_kid)
            .bind(json!({"compromised":compromised,"removed":removed,
                "revoked_sessions":revoked_sessions}))
            .execute(&mut *tx)
            .await?;
    }
    let after = records(&mut tx).await?;
    let result = RotationOutcome {
        current_kid: target_kid.into(),
        removed,
        revoked_sessions,
        jwks: records_jwks(&after),
    };
    tx.commit().await?;
    Ok(result)
}

pub(crate) async fn sign_access(
    state: &AuthState,
    tx: &mut Transaction<'_, Postgres>,
    claims: &Claims,
) -> ApiResult<String> {
    lock(tx).await?;
    let kid: String = sqlx::query_scalar(
        "SELECT kid FROM signing_keys WHERE state='current' AND removed_at IS NULL",
    )
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(unavailable)?;
    let encoding = state.keys.slots.get(&kid).ok_or_else(unavailable)?;
    let session: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT s.id FROM sessions s JOIN accounts a ON a.id=s.account_id
         WHERE s.id=$1 AND s.account_id=$2 AND s.revoked_at IS NULL AND s.expires_at>now()
         AND a.status='active' AND a.kind IN ('guest','full') FOR UPDATE OF s",
    )
    .bind(claims.sid)
    .bind(claims.sub)
    .fetch_optional(&mut **tx)
    .await?;
    if session.is_none() {
        return Err(auth::unauthorized());
    }
    sqlx::query(
        "INSERT INTO session_signing_keys(session_id,kid) VALUES($1,$2) ON CONFLICT DO NOTHING",
    )
    .bind(claims.sid)
    .bind(&kid)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE sessions SET signing_kid=$2 WHERE id=$1")
        .bind(claims.sid)
        .bind(&kid)
        .execute(&mut **tx)
        .await?;
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some(kid);
    jsonwebtoken::encode(&header, claims, encoding).map_err(|_| auth::internal())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{ACCESS_TTL, Account};
    use ed25519_dalek::{SigningKey, pkcs8::EncodePrivateKey};
    use std::{collections::HashMap, sync::Arc};
    use uuid::Uuid;

    fn pem() -> Vec<u8> {
        SigningKey::generate(&mut rand::rngs::OsRng)
            .to_pkcs8_pem(Default::default())
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    fn state(pool: PgPool) -> (AuthState, Vec<u8>, Vec<u8>) {
        let current = pem();
        let next = pem();
        let state = AuthState::new(
            pool,
            "https://accounts.danteb.com".into(),
            std::collections::HashSet::new(),
            "current".into(),
            current.clone(),
            Some(("next".into(), next.clone())),
            vec![8; 32],
            HashMap::new(),
        )
        .unwrap();
        (state, current, next)
    }

    fn claims(account: &Account, sid: Uuid) -> Claims {
        let now = Utc::now().timestamp();
        Claims {
            iss: "https://accounts.danteb.com".into(),
            sub: account.id,
            sid,
            aud: "accounts".into(),
            kind: account.kind.clone(),
            name: account.name.clone(),
            flag: None,
            iat: now,
            exp: now + ACCESS_TTL,
            kv: 1,
        }
    }

    async fn new_issued(state: &AuthState) -> (Account, Uuid, String) {
        let mut tx = state.db.begin().await.unwrap();
        lock(&mut tx).await.unwrap();
        let account = auth::create_guest(&mut tx).await.unwrap();
        let (sid, _, _) = auth::create_session(&mut tx, &account, "current", None)
            .await
            .unwrap();
        let token = sign_access(state, &mut tx, &claims(&account, sid))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (account, sid, token)
    }

    async fn issue_existing(state: &AuthState, account: &Account, sid: Uuid) -> String {
        let mut tx = state.db.begin().await.unwrap();
        lock(&mut tx).await.unwrap();
        let token = sign_access(state, &mut tx, &claims(account, sid))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        token
    }

    async fn age_next(pool: &PgPool) {
        sqlx::query("UPDATE signing_keys SET published_at=now()-interval '24 hours 1 second' WHERE kid='next'")
            .execute(pool).await.unwrap();
    }

    #[test]
    fn stale_registry_and_expired_retirement_are_not_published() {
        let now = Utc::now();
        let record = KeyRecord {
            kid: "retiring".into(),
            public_key: vec![0; 32],
            state: "retiring".into(),
            published_at: now - Duration::days(1),
            activated_at: Some(now - Duration::hours(2)),
            retire_at: Some(now),
            removed_at: None,
            slot: None,
        };
        assert!(!record.visible(now));
        let mut snapshot = RegistrySnapshot {
            records: vec![KeyRecord {
                state: "current".into(),
                retire_at: None,
                ..record
            }],
            synchronized_at: Some(Instant::now()),
        };
        assert_eq!(snapshot.jwks()["keys"].as_array().unwrap().len(), 1);
        snapshot.synchronized_at = Some(Instant::now() - StdDuration::from_secs(6));
        assert_eq!(snapshot.jwks(), json!({"keys":[]}));
        assert!(snapshot.public_key("retiring").is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_prepublish_activation_retirement_and_restart(pool: PgPool) {
        let (state, current, next) = state(pool.clone());
        assert_eq!(state.keys.jwks(), json!({"keys":[]}));
        state.initialize_keys().await.unwrap();
        assert_eq!(state.keys.jwks()["keys"].as_array().unwrap().len(), 2);
        let (_, _, old_token) = new_issued(&state).await;
        assert_eq!(
            rotate_keys(&pool, "next", None).await.unwrap_err().1,
            "key_not_prepublished_24h"
        );
        let active: String =
            sqlx::query_scalar("SELECT kid FROM signing_keys WHERE state='current'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(active, "current");
        age_next(&pool).await;
        let outcome = rotate_keys(&pool, "next", None).await.unwrap();
        assert_eq!(outcome.current_kid, "next");
        let retirement: DateTime<Utc> =
            sqlx::query_scalar("SELECT retire_at FROM signing_keys WHERE kid='current'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(retirement > Utc::now() + Duration::minutes(14));
        state.synchronize_keys().await.unwrap();
        let (_, _, new_token) = new_issued(&state).await;
        assert_eq!(
            jsonwebtoken::decode_header(&new_token)
                .unwrap()
                .kid
                .as_deref(),
            Some("next")
        );
        assert!(
            state
                .keys
                .verify(&old_token, &state.public_origin, "accounts")
                .is_ok()
        );
        let mut restarted = auth::tests::state(pool.clone());
        restarted.keys = Arc::new(
            SigningKeys::from_pem("current".into(), &current, Some(("next".into(), next))).unwrap(),
        );
        restarted.initialize_keys().await.unwrap();
        assert!(
            restarted
                .keys
                .verify(&new_token, &state.public_origin, "accounts")
                .is_ok()
        );
        let active: String =
            sqlx::query_scalar("SELECT kid FROM signing_keys WHERE state='current'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(active, "next");
        sqlx::query(
            "UPDATE signing_keys SET retire_at=now()-interval '1 second' WHERE kid='current'",
        )
        .execute(&pool)
        .await
        .unwrap();
        restarted.synchronize_keys().await.unwrap();
        assert_eq!(restarted.keys.jwks()["keys"].as_array().unwrap().len(), 1);
        assert!(
            restarted
                .keys
                .verify(&old_token, &state.public_origin, "accounts")
                .is_err()
        );
        restarted.initialize_keys().await.unwrap();
        assert_eq!(restarted.keys.jwks()["keys"].as_array().unwrap().len(), 1);
        let removed_events:i64=sqlx::query_scalar(
            "SELECT count(*) FROM events WHERE kind='KeysChanged' AND payload @> '{\"removed\":[\"current\"]}'::jsonb")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(removed_events, 1);
        let wrong = SigningKeys::from_pem("current".into(), &pem(), None).unwrap();
        restarted.keys = Arc::new(wrong);
        assert_eq!(
            restarted.initialize_keys().await.unwrap_err().1,
            "kid_public_key_mismatch"
        );
        assert_eq!(restarted.keys.jwks(), json!({"keys":[]}));
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_emergency_revokes_historical_not_only_latest_signer(pool: PgPool) {
        let (state, _, _) = state(pool.clone());
        let mut legacy = pool.begin().await.unwrap();
        let account = auth::create_guest(&mut legacy).await.unwrap();
        let (sid, _, _) = auth::create_session(&mut legacy, &account, "current", None)
            .await
            .unwrap();
        let _legacy_token = state.keys.sign(&claims(&account, sid)).unwrap();
        legacy.commit().await.unwrap();
        state.initialize_keys().await.unwrap();
        age_next(&pool).await;
        rotate_keys(&pool, "next", None).await.unwrap();
        let newer = issue_existing(&state, &account, sid).await;
        assert_eq!(
            jsonwebtoken::decode_header(&newer).unwrap().kid.as_deref(),
            Some("next")
        );
        let (_, unaffected, _) = new_issued(&state).await;
        let outcome = rotate_keys(&pool, "next", Some("current")).await.unwrap();
        assert_eq!(outcome.revoked_sessions, 1);
        assert_eq!(outcome.removed, ["current"]);
        let revoked: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT revoked_at FROM sessions WHERE id=$1")
                .bind(sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(revoked.is_some());
        let live: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT revoked_at FROM sessions WHERE id=$1")
                .bind(unaffected)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(live.is_none());
        let history: i64 =
            sqlx::query_scalar("SELECT count(*) FROM session_signing_keys WHERE session_id=$1")
                .bind(sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(history, 2);
        let denylisted:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM revocations WHERE kind='sid' AND subject=$1 AND until>now())")
            .bind(sid.to_string()).fetch_one(&pool).await.unwrap();
        assert!(denylisted);
        state.synchronize_keys().await.unwrap();
        assert_eq!(state.keys.jwks()["keys"].as_array().unwrap().len(), 1);
        let replay = rotate_keys(&pool, "next", Some("current")).await.unwrap();
        assert_eq!(replay.revoked_sessions, 0);
        assert!(replay.removed.is_empty());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL and PostgreSQL database-creation privileges"]
    async fn postgres_emergency_serializes_with_inflight_issuance(pool: PgPool) {
        let (state, _, _) = state(pool.clone());
        state.initialize_keys().await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let account = auth::create_guest(&mut tx).await.unwrap();
        let (sid, _, _) = auth::create_session(&mut tx, &account, "current", None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut issuance = pool.begin().await.unwrap();
        lock(&mut issuance).await.unwrap();
        sign_access(&state, &mut issuance, &claims(&account, sid))
            .await
            .unwrap();
        let db = pool.clone();
        let (started, waiting) = tokio::sync::oneshot::channel();
        let mut rotation = tokio::spawn(async move {
            started.send(()).unwrap();
            rotate_keys(&db, "next", Some("current")).await
        });
        waiting.await.unwrap();
        assert!(
            tokio::time::timeout(StdDuration::from_millis(50), &mut rotation)
                .await
                .is_err()
        );
        issuance.commit().await.unwrap();
        let result = rotation.await.unwrap().unwrap();
        assert_eq!(result.revoked_sessions, 1);
        let mut after = pool.begin().await.unwrap();
        let error = sign_access(&state, &mut after, &claims(&account, sid))
            .await
            .unwrap_err();
        assert_eq!(error.0, StatusCode::UNAUTHORIZED);
        after.rollback().await.unwrap();
        let (_, _, token) = new_issued(&state).await;
        assert_eq!(
            jsonwebtoken::decode_header(&token).unwrap().kid.as_deref(),
            Some("next")
        );
    }
}
