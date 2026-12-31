use crate::protocol::*;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};
use thiserror::Error;

pub const REVOKED_CLOSE_CODE: u16 = 4401;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub id: AccountId,
    pub sid: SessionId,
    pub kid: String,
    pub name: String,
    pub flag: Option<String>,
    pub guest: bool,
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("invalid access token")]
    InvalidToken,
    #[error("signing key is unavailable")]
    UnknownKey,
    #[error("session or account was revoked")]
    Revoked,
    #[error("admission state needs reconciliation")]
    NeedsSnapshot,
    #[error("invalid JWKS")]
    InvalidJwks,
    #[error("Hello must be the first frame within five seconds")]
    HelloRequired,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdmissionState {
    pub jwks: Jwks,
    pub revoked_sids: HashMap<SessionId, i64>,
    pub suspended_accounts: HashSet<AccountId>,
    pub seq: Option<u64>,
    #[serde(default)]
    pub needs_snapshot: bool,
    #[serde(default)]
    pub removed_kids: HashSet<String>,
}

#[derive(Clone)]
pub struct TokenVerifier {
    issuer: String,
    audience: String,
    state: Arc<RwLock<AdmissionState>>,
}

impl TokenVerifier {
    pub fn new(issuer: impl Into<String>, audience: impl Into<String>) -> Self {
        Self {
            issuer: issuer.into(),
            audience: audience.into(),
            state: Arc::new(RwLock::new(AdmissionState::default())),
        }
    }

    pub fn from_state(
        issuer: impl Into<String>,
        audience: impl Into<String>,
        state: AdmissionState,
    ) -> Result<Self, AuthError> {
        validate_jwks(&state.jwks)?;
        Ok(Self {
            issuer: issuer.into(),
            audience: audience.into(),
            state: Arc::new(RwLock::new(state)),
        })
    }

    pub fn state(&self) -> Result<AdmissionState, AuthError> {
        self.state
            .read()
            .map(|s| s.clone())
            .map_err(|_| AuthError::NeedsSnapshot)
    }

    /// Reconcile an established socket after a subscriber lag. Token expiry
    /// alone never disconnects a socket that was validly admitted.
    pub fn admitted_player_allowed(&self, player: &Player, now: i64) -> bool {
        self.state.read().is_ok_and(|state| {
            state.jwks.keys.iter().any(|key| key.kid == player.kid)
                && !state
                    .revoked_sids
                    .get(&player.sid)
                    .is_some_and(|until| *until > now)
                && !state.suspended_accounts.contains(&player.id)
        })
    }

    pub fn replace_jwks(&self, jwks: Jwks) -> Result<(), AuthError> {
        validate_jwks(&jwks)?;
        let mut state = self.state.write().map_err(|_| AuthError::NeedsSnapshot)?;
        state.jwks = Jwks {
            keys: jwks
                .keys
                .into_iter()
                .filter(|k| !state.removed_kids.contains(&k.kid))
                .collect(),
        };
        Ok(())
    }

    pub fn require_snapshot(&self) -> Result<(), AuthError> {
        self.state
            .write()
            .map_err(|_| AuthError::NeedsSnapshot)?
            .needs_snapshot = true;
        Ok(())
    }

    /// Returns true if this event closes an established socket. Also use this
    /// for sockets whose original token has since expired.
    pub fn closes_player(event: &AccountsEvent, player: &Player, now: i64) -> bool {
        match event {
            AccountsEvent::Revoked { sid, .. } => sid == &player.sid,
            AccountsEvent::Suspended { account_id } => account_id == &player.id,
            AccountsEvent::KeysChanged { removed } => removed.contains(&player.kid),
            AccountsEvent::Snapshot {
                revoked_sids,
                suspended_accounts,
                keys,
            } => {
                revoked_sids
                    .iter()
                    .any(|r| r.sid == player.sid && r.until > now)
                    || suspended_accounts.contains(&player.id)
                    || !keys.keys.iter().any(|k| k.kid == player.kid)
            }
            _ => false,
        }
    }

    /// A stream without a known cursor fails closed until a snapshot. Sequence
    /// numbers increase globally, so gaps from game-specific filtering are valid.
    pub fn apply_event(&self, envelope: &EventEnvelope, now: i64) -> Result<bool, AuthError> {
        let mut state = self.state.write().map_err(|_| AuthError::NeedsSnapshot)?;
        // A snapshot opens a stream, so it is always the latest word. Its number can
        // be lower than ours: accounts forgets events after a day.
        if !matches!(envelope.event, AccountsEvent::Snapshot { .. }) {
            if envelope.seq != 0 && state.seq.is_some_and(|seq| envelope.seq <= seq) {
                return Ok(false);
            }
            if state.needs_snapshot || state.seq.is_none() {
                state.needs_snapshot = true;
                return Err(AuthError::NeedsSnapshot);
            }
        }
        match &envelope.event {
            AccountsEvent::Snapshot {
                revoked_sids,
                suspended_accounts,
                keys,
            } => {
                if validate_jwks(keys).is_err() {
                    state.needs_snapshot = true;
                    return Err(AuthError::InvalidJwks);
                }
                state.jwks = Jwks {
                    keys: keys
                        .keys
                        .iter()
                        .filter(|k| !state.removed_kids.contains(&k.kid))
                        .cloned()
                        .collect(),
                };
                state.revoked_sids = revoked_sids
                    .iter()
                    .filter(|r| r.until > now)
                    .map(|r| (r.sid, r.until))
                    .collect();
                state.suspended_accounts = suspended_accounts.iter().copied().collect();
                state.needs_snapshot = false;
            }
            AccountsEvent::Revoked { sid, until } => {
                state
                    .revoked_sids
                    .entry(*sid)
                    .and_modify(|old| *old = (*old).max(*until))
                    .or_insert(*until);
            }
            AccountsEvent::Suspended { account_id } => {
                state.suspended_accounts.insert(*account_id);
            }
            AccountsEvent::Unsuspended { account_id } => {
                state.suspended_accounts.remove(account_id);
            }
            AccountsEvent::KeysChanged { removed } => {
                state.removed_kids.extend(removed.iter().cloned());
                state.jwks.keys.retain(|k| !removed.contains(&k.kid));
            }
            _ => {}
        }
        if envelope.seq != 0 || matches!(envelope.event, AccountsEvent::Snapshot { .. }) {
            state.seq = Some(envelope.seq);
        }
        state.revoked_sids.retain(|_, until| *until > now);
        Ok(true)
    }

    pub fn verify(&self, token: &str, now: i64) -> Result<Player, AuthError> {
        let state = self.state.read().map_err(|_| AuthError::NeedsSnapshot)?;
        if state.needs_snapshot {
            return Err(AuthError::NeedsSnapshot);
        }
        let header = decode_header(token).map_err(|_| AuthError::InvalidToken)?;
        if header.alg != Algorithm::EdDSA {
            return Err(AuthError::InvalidToken);
        }
        let kid = header.kid.ok_or(AuthError::UnknownKey)?;
        let jwk = state
            .jwks
            .keys
            .iter()
            .find(|k| k.kid == kid)
            .ok_or(AuthError::UnknownKey)?;
        let key = DecodingKey::from_ed_components(&jwk.x).map_err(|_| AuthError::InvalidJwks)?;
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.validate_exp = false;
        validation.set_audience(&[&self.audience]);
        validation.set_issuer(&[&self.issuer]);
        let claims = decode::<AccessClaims>(token, &key, &validation)
            .map_err(|_| AuthError::InvalidToken)?
            .claims;
        if claims.exp <= now
            || claims.iat > now.saturating_add(300)
            || claims.exp <= claims.iat
            || claims.exp.saturating_sub(claims.iat) > 600
            || claims.kv != 1
            || claims.aud != self.audience
            || claims.iss != self.issuer
        {
            return Err(AuthError::InvalidToken);
        }
        if state
            .revoked_sids
            .get(&claims.sid)
            .is_some_and(|until| *until > now)
            || state.suspended_accounts.contains(&claims.sub)
        {
            return Err(AuthError::Revoked);
        }
        Ok(Player {
            id: claims.sub,
            sid: claims.sid,
            kid,
            name: claims.name,
            flag: claims.flag,
            guest: claims.kind == AccountKind::Guest,
        })
    }
}

fn validate_jwks(jwks: &Jwks) -> Result<(), AuthError> {
    use base64::Engine;
    let mut kids = HashSet::new();
    for key in &jwks.keys {
        if key.kid.is_empty()
            || !kids.insert(&key.kid)
            || key.kty != "OKP"
            || key.crv != "Ed25519"
            || key.alg.as_deref().is_some_and(|alg| alg != "EdDSA")
            || key.usage.as_deref().is_some_and(|usage| usage != "sig")
            || base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(&key.x)
                .map_or(true, |v| v.len() != 32)
        {
            return Err(AuthError::InvalidJwks);
        }
    }
    Ok(())
}

pub struct HelloAuth {
    deadline: Instant,
    consumed: bool,
}

impl HelloAuth {
    pub fn new(connected_at: Instant) -> Self {
        Self {
            deadline: connected_at + Duration::from_secs(5),
            consumed: false,
        }
    }

    pub fn receive_frame(
        &mut self,
        received_at: Instant,
        frame: &str,
        verifier: &TokenVerifier,
        now: i64,
    ) -> Result<Player, AuthError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Hello {
            r#type: String,
            token: String,
        }
        let was_consumed = std::mem::replace(&mut self.consumed, true);
        if was_consumed || received_at >= self.deadline {
            return Err(AuthError::HelloRequired);
        }
        let hello: Hello = serde_json::from_str(frame).map_err(|_| AuthError::HelloRequired)?;
        if hello.r#type != "Hello" {
            return Err(AuthError::HelloRequired);
        }
        verifier.verify(&hello.token, now)
    }

    pub async fn wait<F>(
        &mut self,
        first_frame: F,
        verifier: &TokenVerifier,
        now: i64,
    ) -> Result<Player, AuthError>
    where
        F: Future<Output = Option<String>>,
    {
        let frame = tokio::time::timeout_at(self.deadline.into(), first_frame)
            .await
            .map_err(|_| {
                self.consumed = true;
                AuthError::HelloRequired
            })?
            .ok_or(AuthError::HelloRequired)?;
        self.receive_frame(Instant::now(), &frame, verifier, now)
    }
}
