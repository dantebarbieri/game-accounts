//! Explicitly opt-in, in-process development issuer and accounts transport.
//! Never enable this feature in production game images.
use crate::{
    client::{EventStream, Transport, WireResponse},
    protocol::*,
};
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey};
use futures_util::stream;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};
use tokio::sync::broadcast;

pub struct FakeIssuer {
    key: SigningKey,
    pub issuer: String,
    pub kid: String,
}

impl FakeIssuer {
    pub fn new(issuer: impl Into<String>) -> Self {
        Self {
            key: SigningKey::generate(&mut OsRng),
            issuer: issuer.into(),
            kid: "dev-ed25519".into(),
        }
    }

    pub fn jwks(&self) -> Jwks {
        Jwks {
            keys: vec![Jwk {
                kid: self.kid.clone(),
                kty: "OKP".into(),
                crv: "Ed25519".into(),
                x: URL_SAFE_NO_PAD.encode(self.key.verifying_key().as_bytes()),
                alg: Some("EdDSA".into()),
                usage: Some("sig".into()),
            }],
        }
    }

    pub fn issue(&self, claims: &AccessClaims) -> String {
        let header = URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&json!({"alg": "EdDSA", "typ": "JWT", "kid": self.kid})).unwrap(),
        );
        let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let unsigned = format!("{header}.{claims}");
        format!(
            "{unsigned}.{}",
            URL_SAFE_NO_PAD.encode(self.key.sign(unsigned.as_bytes()).to_bytes())
        )
    }
}

#[derive(Debug, Clone)]
pub struct FakeMatch {
    pub open: OpenMatch,
    pub outcomes: Vec<SeatOutcome>,
    pub terminal: Option<Terminal>,
}

#[derive(Default)]
struct FakeState {
    matches: HashMap<MatchRef, FakeMatch>,
    calls: Vec<(String, String, Option<Value>)>,
    statuses: VecDeque<u16>,
    seq: u64,
    revoked: Vec<RevokedSession>,
    suspended: Vec<AccountId>,
    bots: Vec<BotProfile>,
    history: HashMap<MatchRef, Value>,
}

pub struct FakeAccounts {
    pub issuer: FakeIssuer,
    state: Mutex<FakeState>,
    events: broadcast::Sender<EventEnvelope>,
    lose_response: AtomicBool,
}

impl Default for FakeAccounts {
    fn default() -> Self {
        let (events, _) = broadcast::channel(128);
        Self {
            issuer: FakeIssuer::new("https://accounts.danteb.com"),
            state: Mutex::new(FakeState::default()),
            events,
            lose_response: AtomicBool::new(false),
        }
    }
}

impl FakeAccounts {
    pub fn set_bots(&self, bots: Vec<BotProfile>) {
        self.state.lock().unwrap().bots = bots;
    }

    pub fn fail_next(&self, status: u16) {
        self.state.lock().unwrap().statuses.push_back(status);
    }
    pub fn lose_next_response(&self) {
        self.lose_response.store(true, Ordering::SeqCst);
    }
    pub fn match_state(&self, id: MatchRef) -> Option<FakeMatch> {
        self.state.lock().unwrap().matches.get(&id).cloned()
    }
    /// History reports accepted by the fake, keyed by local_ref.
    pub fn history(&self, id: MatchRef) -> Option<HistoryReport> {
        self.state
            .lock()
            .unwrap()
            .history
            .get(&id)
            .map(|v| serde_json::from_value(v.clone()).unwrap())
    }
    pub fn history_count(&self) -> usize {
        self.state.lock().unwrap().history.len()
    }
    pub fn calls(&self) -> Vec<(String, String, Option<Value>)> {
        self.state.lock().unwrap().calls.clone()
    }
    pub fn result_count(&self) -> usize {
        self.state
            .lock()
            .unwrap()
            .matches
            .values()
            .filter(|m| matches!(m.terminal, Some(Terminal::Result(_))))
            .count()
    }

    pub fn publish(&self, event: AccountsEvent) {
        let mut state = self.state.lock().unwrap();
        match &event {
            AccountsEvent::Revoked { sid, until } => state.revoked.push(RevokedSession {
                sid: *sid,
                until: *until,
            }),
            AccountsEvent::Suspended { account_id } => state.suspended.push(*account_id),
            AccountsEvent::Unsuspended { account_id } => {
                state.suspended.retain(|a| a != account_id)
            }
            _ => {}
        }
        state.seq += 1;
        let _ = self.events.send(EventEnvelope {
            seq: state.seq,
            event,
        });
    }

    fn process(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<WireResponse, String> {
        let mut state = self.state.lock().unwrap();
        state.calls.push((method.into(), path.into(), body.clone()));
        if let Some(status) = state.statuses.pop_front() {
            return Ok(WireResponse {
                status,
                body: Value::Null,
            });
        }
        let response = |status, body| Ok(WireResponse { status, body });
        if path == "/internal/v1/health" {
            return response(200, json!({"ok": true}));
        }
        if path == "/.well-known/jwks.json" {
            return response(200, serde_json::to_value(self.issuer.jwks()).unwrap());
        }
        if path == "/internal/v1/bots" {
            return response(200, json!(state.bots));
        }
        if let Some(id) = path.strip_prefix("/internal/v1/history/") {
            let id = id.parse::<MatchRef>().map_err(|e| e.to_string())?;
            let body = body.unwrap_or(Value::Null);
            if serde_json::from_value::<HistoryReport>(body.clone()).is_err() {
                return response(422, json!({"error": "invalid_history"}));
            }
            return match state.history.get(&id) {
                Some(existing) if existing != &body => {
                    response(409, json!({"error": "history_conflict"}))
                }
                Some(_) => response(200, json!({"status": "duplicate"})),
                None => {
                    state.history.insert(id, body);
                    response(200, json!({"status": "stored"}))
                }
            };
        }
        let Some(tail) = path.strip_prefix("/internal/v1/matches/") else {
            return response(200, json!({}));
        };
        let mut parts = tail.split('/');
        let id = parts
            .next()
            .unwrap()
            .parse::<MatchRef>()
            .map_err(|e| e.to_string())?;
        let operation = parts.next();
        let body = body.unwrap_or(Value::Null);
        if method == "PUT" && operation.is_none() {
            let open: OpenMatch = serde_json::from_value(body).map_err(|e| e.to_string())?;
            if let Some(existing) = state.matches.get(&id) {
                if existing.open != open {
                    return response(409, json!({"error": "conflict"}));
                }
            } else {
                state.matches.insert(
                    id,
                    FakeMatch {
                        open,
                        outcomes: vec![],
                        terminal: None,
                    },
                );
            }
            return response(200, json!({"rated_at_open": true, "reasons": []}));
        }
        let Some(game) = state.matches.get_mut(&id) else {
            return if operation == Some("abandon") {
                response(200, json!({"unknown": true}))
            } else {
                response(404, Value::Null)
            };
        };
        match operation {
            Some("seat-outcomes") => {
                let outcome: SeatOutcome =
                    serde_json::from_value(body).map_err(|e| e.to_string())?;
                if let Some(existing) = game.outcomes.iter().find(|o| o.seat == outcome.seat) {
                    if existing != &outcome {
                        return response(409, json!({"error": "conflict"}));
                    }
                } else {
                    game.outcomes.push(outcome);
                }
            }
            Some("result") => {
                let result = serde_json::from_value::<MatchResult>(body["payload"].clone())
                    .map_err(|e| e.to_string())?;
                let terminal = Terminal::Result(result);
                if game
                    .terminal
                    .as_ref()
                    .is_some_and(|existing| existing != &terminal)
                {
                    return response(409, json!({"error": "conflict"}));
                }
                game.terminal = Some(terminal);
            }
            Some("abandon") if game.terminal.is_none() => {
                let reason = serde_json::from_value::<AbandonReason>(body["reason"].clone())
                    .map_err(|e| e.to_string())?;
                let forfeits: Vec<_> = game
                    .outcomes
                    .iter()
                    .filter(|o| o.kind != OutcomeKind::Finished)
                    .collect();
                if forfeits.is_empty() {
                    game.terminal = Some(Terminal::Abandon { reason });
                } else {
                    let mut placements: Vec<_> = game
                        .outcomes
                        .iter()
                        .filter_map(|o| {
                            o.place.map(|place| Placement {
                                seat: o.seat,
                                place,
                            })
                        })
                        .collect();
                    let unresolved_place = placements.len() as u16 + 1;
                    for seat in &game.open.seats {
                        if !game.outcomes.iter().any(|o| o.seat == seat.seat) {
                            placements.push(Placement {
                                seat: seat.seat,
                                place: unresolved_place,
                            });
                        }
                    }
                    let mut forfeits = forfeits;
                    forfeits.sort_by_key(|o| (o.at, o.seat));
                    for (index, outcome) in forfeits.into_iter().enumerate() {
                        placements.push(Placement {
                            seat: outcome.seat,
                            place: game.open.seats.len() as u16 - index as u16,
                        });
                    }
                    placements.sort_by_key(|p| p.seat);
                    game.terminal = Some(Terminal::Result(MatchResult {
                        placements,
                        ended_at: 0,
                        duration_secs: 0,
                        moves: 0,
                        extra: json!({"synthesized": true}),
                    }));
                }
            }
            _ => {}
        }
        response(200, json!({}))
    }
}

#[async_trait]
impl Transport for FakeAccounts {
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<WireResponse, String> {
        let result = self.process(method, path, body);
        if self.lose_response.swap(false, Ordering::SeqCst) {
            return Err("simulated lost response after commit".into());
        }
        result
    }

    async fn events(&self, cursor: Option<u64>) -> Result<EventStream, String> {
        let receiver = self.events.subscribe();
        let state = self.state.lock().unwrap();
        let initial = (cursor != Some(state.seq)).then(|| EventEnvelope {
            seq: state.seq,
            event: AccountsEvent::Snapshot {
                revoked_sids: state.revoked.clone(),
                suspended_accounts: state.suspended.clone(),
                keys: self.issuer.jwks(),
            },
        });
        Ok(Box::pin(stream::unfold(
            (initial, receiver),
            |(initial, mut receiver)| async move {
                if let Some(initial) = initial {
                    return Some((Ok(initial), (None, receiver)));
                }
                match receiver.recv().await {
                    Ok(event) => Some((Ok(event), (None, receiver))),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        Some((Err("event cursor lost".into()), (None, receiver)))
                    }
                    Err(_) => None,
                }
            },
        )))
    }
}
