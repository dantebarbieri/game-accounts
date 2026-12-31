use crate::{
    auth::{AdmissionState, AuthError, Player, TokenVerifier},
    health::{Health, HealthMachine, Unavailability},
    protocol::*,
    store::{Acknowledged, DeliveryItem, RecordError, Staged, Store, StoreTx},
};
use async_trait::async_trait;
use futures_util::{Stream, StreamExt};
use serde_json::{json, Value};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    sync::{broadcast, watch, Notify},
    task::JoinHandle,
};

/// How often the event stream is opened again for a full snapshot, in case it
/// missed that an account was deleted.
const SNAPSHOT_EVERY: Duration = Duration::from_secs(3600);

pub type EventStream = Pin<Box<dyn Stream<Item = Result<EventEnvelope, String>> + Send>>;

#[derive(Debug, Clone)]
pub struct WireResponse {
    pub status: u16,
    pub body: Value,
}

#[async_trait]
pub trait Transport: Send + Sync + 'static {
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<WireResponse, String>;
    async fn events(&self, _cursor: Option<u64>) -> Result<EventStream, String> {
        Err("event stream not implemented by transport".into())
    }
}

pub struct HttpTransport {
    base: String,
    credential: String,
    http: reqwest::Client,
    streaming: reqwest::Client,
}

impl HttpTransport {
    pub fn new(base: &str, credential: String) -> Result<Self, ClientError> {
        let url = reqwest::Url::parse(base).map_err(|e| ClientError::Config(e.to_string()))?;
        if !["http", "https"].contains(&url.scheme())
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || credential.is_empty()
        {
            return Err(ClientError::Config(
                "invalid internal URL or empty credential".into(),
            ));
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(20))
            .build()?;
        let streaming = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            // The service sends something at least every ten seconds.
            .read_timeout(Duration::from_secs(45))
            .build()?;
        Ok(Self {
            base: base.trim_end_matches('/').into(),
            credential,
            http,
            streaming,
        })
    }
}

#[async_trait]
impl Transport for HttpTransport {
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<WireResponse, String> {
        let method = method
            .parse::<reqwest::Method>()
            .map_err(|e| e.to_string())?;
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.credential);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Ok(WireResponse {
                status,
                body: Value::Null,
            });
        }
        let bytes = bounded_body(response, 1024 * 1024).await?;
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Ok(WireResponse { status, body })
    }

    async fn events(&self, cursor: Option<u64>) -> Result<EventStream, String> {
        let mut request = self
            .streaming
            .get(format!("{}/internal/v1/events", self.base))
            .bearer_auth(&self.credential)
            .header("Accept", "text/event-stream");
        if let Some(cursor) = cursor {
            request = request.header("Last-Event-ID", cursor.to_string());
        }
        let response = request
            .send()
            .await
            .map_err(|e| e.to_string())?
            .error_for_status()
            .map_err(|e| e.to_string())?;
        let stream = response.bytes_stream();
        let state = (Box::pin(stream), Vec::<u8>::new(), false);
        Ok(Box::pin(futures_util::stream::unfold(
            state,
            |(mut stream, mut buffer, mut done)| async move {
                loop {
                    if let Some((at, len)) = sse_boundary(&buffer) {
                        let frame = buffer.drain(..at + len).collect::<Vec<_>>();
                        match parse_sse(&frame[..at]) {
                            Ok(Some(envelope)) => {
                                return Some((Ok(envelope), (stream, buffer, done)))
                            }
                            Ok(None) => continue,
                            Err(error) => return Some((Err(error), (stream, Vec::new(), true))),
                        }
                    }
                    if done {
                        return None;
                    }
                    match stream.next().await {
                        Some(Ok(bytes)) => {
                            buffer.extend_from_slice(&bytes);
                            if buffer.len() > 1024 * 1024 {
                                return Some((
                                    Err("oversized SSE frame".into()),
                                    (stream, Vec::new(), true),
                                ));
                            }
                        }
                        Some(Err(error)) => {
                            return Some((Err(error.to_string()), (stream, Vec::new(), true)))
                        }
                        None => done = true,
                    }
                }
            },
        )))
    }
}

async fn bounded_body(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(bytes) = stream.next().await {
        let bytes = bytes.map_err(|e| e.to_string())?;
        if body.len().saturating_add(bytes.len()) > limit {
            return Err("oversized accounts response".into());
        }
        body.extend_from_slice(&bytes);
    }
    Ok(body)
}

fn sse_boundary(bytes: &[u8]) -> Option<(usize, usize)> {
    [
        bytes.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2)),
        bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| (i, 4)),
    ]
    .into_iter()
    .flatten()
    .min_by_key(|(index, _)| *index)
}

fn parse_sse(bytes: &[u8]) -> Result<Option<EventEnvelope>, String> {
    let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
    let mut data = String::new();
    let mut id = None;
    let mut event_name = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        } else if let Some(value) = line.strip_prefix("id:") {
            id = Some(value.trim().parse::<u64>().map_err(|e| e.to_string())?);
        } else if let Some(value) = line.strip_prefix("event:") {
            event_name = Some(value.trim());
        }
    }
    if data.is_empty() {
        return Ok(None);
    }
    let mut value: Value = serde_json::from_str(&data).map_err(|e| e.to_string())?;
    let object = value.as_object_mut().ok_or("invalid event")?;
    if let Some(event_name) = event_name.filter(|name| *name != "accounts" && *name != "message") {
        if object
            .get("type")
            .is_some_and(|kind| kind.as_str() != Some(event_name))
        {
            return Err("SSE event discriminator mismatch".into());
        }
        object.insert("type".into(), json!(event_name));
    }
    if object.get("type").and_then(Value::as_str) == Some("Revoked") {
        if let Some(kind) = object
            .get("kind")
            .and_then(Value::as_str)
            .map(str::to_owned)
        {
            let subject = object
                .get("subject")
                .cloned()
                .ok_or("revocation missing subject")?;
            match kind.as_str() {
                "sid" => {
                    object.insert("sid".into(), subject);
                }
                "account" => {
                    object.insert("type".into(), json!("Suspended"));
                    object.insert("account_id".into(), subject);
                }
                "key" => {
                    object.insert("type".into(), json!("KeysChanged"));
                    object.insert("removed".into(), json!([subject]));
                }
                _ => return Err("unknown revocation kind".into()),
            }
        }
    }
    if let Some(id) = id {
        if value.get("seq").is_some_and(|seq| seq.as_u64() != Some(id)) {
            return Err("SSE cursor mismatch".into());
        }
        value
            .as_object_mut()
            .ok_or("invalid event")?
            .insert("seq".into(), json!(id));
    }
    value
        .as_object_mut()
        .ok_or("invalid event")?
        .entry("seq")
        .or_insert(json!(0));
    serde_json::from_value(value)
        .map(Some)
        .map_err(|e| e.to_string())
}

pub struct ClientConfig {
    pub internal_url: String,
    pub public_url: String,
    pub game_id: String,
    pub credential: String,
    pub state_dir: PathBuf,
}

impl ClientConfig {
    pub fn from_env() -> Result<Self, ClientError> {
        let required =
            |key| std::env::var(key).map_err(|_| ClientError::Config(format!("{key} must be set")));
        let credential_path = required("ACCOUNTS_CREDENTIAL_FILE")?;
        let credential = std::fs::read_to_string(credential_path)
            .map_err(|e| ClientError::Config(e.to_string()))?
            .trim()
            .to_owned();
        Ok(Self {
            internal_url: required("ACCOUNTS_INTERNAL_URL")?,
            public_url: required("ACCOUNTS_PUBLIC_URL")?,
            game_id: required("ACCOUNTS_GAME_ID")?,
            credential,
            state_dir: PathBuf::from(required("STATE_DIR")?),
        })
    }
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("accounts configuration: {0}")]
    Config(String),
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error(transparent)]
    Auth(#[from] AuthError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("accounts transport: {0}")]
    Transport(String),
}

#[derive(Debug, Error)]
pub enum QueuedOpenError {
    #[error(transparent)]
    Record(#[from] RecordError),
    #[error("queue room requires source=queue and request_id")]
    Invalid,
    #[error("accounts rejected queue open ({0})")]
    Rejected(u16),
    #[error("join deadline passed; no-contest abandon is durable")]
    Deadline,
    #[error("invalid open acknowledgment")]
    InvalidResponse,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DeliveryReport {
    pub acknowledged: u32,
    pub retried: u32,
    pub parked: u32,
    pub conflicts: u32,
}

#[derive(Clone)]
pub struct AccountsClient {
    verifier: TokenVerifier,
    store: Store,
    transport: Arc<dyn Transport>,
    health: Arc<Mutex<HealthMachine>>,
    events: broadcast::Sender<EventEnvelope>,
    refresh_keys: Arc<Notify>,
    resend_turns: Arc<Notify>,
    admission_update: Arc<tokio::sync::Mutex<()>>,
}

impl AccountsClient {
    pub async fn from_env() -> Result<Self, ClientError> {
        Self::connect(ClientConfig::from_env()?).await
    }

    pub async fn connect(config: ClientConfig) -> Result<Self, ClientError> {
        tokio::fs::create_dir_all(&config.state_dir)
            .await
            .map_err(|e| ClientError::Config(e.to_string()))?;
        let path = config.state_dir.join("game.db");
        let url = format!("sqlite:{}?mode=rwc", path.to_string_lossy());
        let store = Store::connect(&url).await?;
        let transport = Arc::new(HttpTransport::new(&config.internal_url, config.credential)?);
        Self::with_transport(
            config.public_url.trim_end_matches('/'),
            &config.game_id,
            store,
            transport,
            unix_now(),
        )
        .await
    }

    pub async fn with_transport(
        issuer: &str,
        audience: &str,
        store: Store,
        transport: Arc<dyn Transport>,
        now: i64,
    ) -> Result<Self, ClientError> {
        let verifier = match store.cache_get::<AdmissionState>("admission").await? {
            Some(state) => TokenVerifier::from_state(issuer, audience, state)?,
            None => {
                let verifier = TokenVerifier::new(issuer, audience);
                verifier.require_snapshot()?;
                verifier
            }
        };
        store.record_startup(now).await?;
        let history = store
            .cache_get("accounts_unavailability")
            .await?
            .unwrap_or_default();
        let mut health = HealthMachine::with_history(now, history);
        store
            .cache_put("accounts_unavailability", &health.intervals(now))
            .await?;
        let (events, _) = broadcast::channel(256);
        Ok(Self {
            verifier,
            store,
            transport,
            health: Arc::new(Mutex::new(health)),
            events,
            refresh_keys: Arc::new(Notify::new()),
            resend_turns: Arc::new(Notify::new()),
            admission_update: Arc::new(tokio::sync::Mutex::new(())),
        })
    }

    pub fn verifier(&self) -> &TokenVerifier {
        &self.verifier
    }
    pub fn store(&self) -> &Store {
        &self.store
    }
    pub fn events(&self) -> broadcast::Receiver<EventEnvelope> {
        self.events.subscribe()
    }
    pub fn verify(&self, token: &str) -> Result<Player, AuthError> {
        self.verify_at(token, unix_now())
    }
    pub fn verify_at(&self, token: &str, now: i64) -> Result<Player, AuthError> {
        let result = self.verifier.verify(token, now);
        if matches!(result, Err(AuthError::UnknownKey)) {
            self.refresh_keys.notify_one();
        }
        result
    }
    pub fn status(&self) -> Health {
        self.status_at(unix_now())
    }
    pub fn status_at(&self, now: i64) -> Health {
        self.health
            .lock()
            .map(|mut h| h.status(now))
            .unwrap_or(Health::Unknown)
    }
    pub fn penalties_allowed(&self) -> bool {
        self.status() == Health::Up
    }
    pub fn unavailability(&self, now: i64) -> Vec<Unavailability> {
        self.health
            .lock()
            .map(|mut h| h.intervals(now).to_vec())
            .unwrap_or_else(|_| {
                vec![Unavailability {
                    from_at: i64::MIN,
                    to_at: None,
                }]
            })
    }

    pub async fn clock_intervals(&self, now: i64) -> Result<Vec<Unavailability>, RecordError> {
        let accounts = self.unavailability(now);
        self.store
            .cache_put("accounts_unavailability", &accounts)
            .await?;
        let mut intervals = self.store.server_unavailability().await?;
        intervals.extend(accounts);
        Ok(intervals)
    }

    pub async fn open_match(
        &self,
        tx: &mut StoreTx<'_>,
        open: OpenMatch,
    ) -> Result<Staged, RecordError> {
        if open.source == MatchSource::Queue {
            return Err(RecordError::Invalid(
                "queue rooms require open_queued_match",
            ));
        }
        tx.open_match(open).await
    }
    pub async fn seat_outcome(
        &self,
        tx: &mut StoreTx<'_>,
        id: MatchRef,
        outcome: SeatOutcome,
    ) -> Result<Staged, RecordError> {
        tx.seat_outcome(id, outcome).await
    }
    pub async fn report_result(
        &self,
        tx: &mut StoreTx<'_>,
        id: MatchRef,
        result: MatchResult,
    ) -> Result<Staged, RecordError> {
        tx.report_result(id, result).await
    }
    pub async fn abandon(
        &self,
        tx: &mut StoreTx<'_>,
        id: MatchRef,
        reason: AbandonReason,
    ) -> Result<Staged, RecordError> {
        tx.abandon(id, reason).await
    }

    /// One committed item per match per pass; a parked head blocks that match,
    /// not other matches. A single worker owns delivery for a Store.
    pub async fn deliver_once(&self, now: i64) -> Result<DeliveryReport, ClientError> {
        let _guard = self.store.delivery_lock.lock().await;
        let mut report = DeliveryReport::default();
        for (id, entry, attempts) in self.store.pending(now, 128).await? {
            let Some(item) = entry.next_item() else {
                continue;
            };
            let (method, path, body) = delivery_request(id, &item)?;
            match self.transport.request(method, &path, Some(body)).await {
                Ok(response) if (200..300).contains(&response.status) || response.status == 409 => {
                    if response.status == 409 {
                        tracing::error!(%id, "accounts ledger conflict acknowledged");
                        report.conflicts += 1;
                    }
                    let opened = if matches!(item, DeliveryItem::Open(_)) && response.status != 409
                    {
                        match serde_json::from_value::<Opened>(response.body) {
                            Ok(opened) => Some(opened),
                            Err(_) => {
                                self.store.failed(id, now, attempts, false).await?;
                                report.retried += 1;
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    self.store.acknowledge(id, &item, opened).await?;
                    report.acknowledged += 1;
                }
                Ok(response) if response.status == 422 => {
                    tracing::error!(%id, "accounts ledger item parked after 422; operator action required");
                    self.store.failed(id, now, attempts, true).await?;
                    report.parked += 1;
                }
                _ => {
                    self.store.failed(id, now, attempts, false).await?;
                    report.retried += 1;
                }
            }
        }
        for (id, history, attempts) in self.store.pending_history(now, 128).await? {
            let path = format!("/internal/v1/history/{id}");
            let body = serde_json::to_value(&history).map_err(RecordError::from)?;
            match self.transport.request("PUT", &path, Some(body)).await {
                Ok(response) if (200..300).contains(&response.status) || response.status == 409 => {
                    if response.status == 409 {
                        tracing::error!(%id, "accounts history conflict acknowledged");
                        report.conflicts += 1;
                    }
                    self.store.history_delivered(id, &history).await?;
                    report.acknowledged += 1;
                }
                Ok(response) if response.status == 422 => {
                    tracing::error!(%id, "accounts history report parked after 422; operator action required");
                    self.store.history_failed(id, now, attempts, true).await?;
                    report.parked += 1;
                }
                _ => {
                    self.store.history_failed(id, now, attempts, false).await?;
                    report.retried += 1;
                }
            }
        }
        Ok(report)
    }

    pub async fn report_history(
        &self,
        tx: &mut StoreTx<'_>,
        id: MatchRef,
        report: &HistoryReport,
    ) -> Result<Staged, RecordError> {
        tx.report_history(id, report).await
    }

    pub async fn open_queued_match(
        &self,
        open: OpenMatch,
        deadline: Instant,
    ) -> Result<Opened, QueuedOpenError> {
        if open.source != MatchSource::Queue || open.request_id.is_none() {
            return Err(QueuedOpenError::Invalid);
        }
        let id = open.local_ref;
        let mut tx = self.store.begin().await?;
        let _staged = tx.open_match(open.clone()).await?;
        let mut entry = tx.load(id).await?.ok_or(RecordError::MissingMatch)?;
        if let Some(opened) = entry.opened {
            return Ok(opened);
        }
        if entry.terminal.is_some() {
            return Err(RecordError::Conflict.into());
        }
        entry.queued_waiting = true;
        tx.save(id, &entry).await?;
        tx.commit().await?;
        let body = serde_json::to_value(&open).map_err(RecordError::from)?;
        let path = format!("/internal/v1/matches/{id}");
        let mut delay = Duration::from_secs(1);
        loop {
            if Instant::now() >= deadline {
                break;
            }
            let request = self.transport.request("PUT", &path, Some(body.clone()));
            let response = tokio::time::timeout_at(deadline.into(), request).await;
            match response {
                Ok(Ok(response)) if (200..300).contains(&response.status) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    let opened = match serde_json::from_value::<Opened>(response.body) {
                        Ok(value) => value,
                        Err(_) => {
                            self.cancel_unknown_queue(id).await?;
                            return Err(QueuedOpenError::InvalidResponse);
                        }
                    };
                    let mut tx = self.store.begin().await?;
                    let mut entry = tx.load(id).await?.ok_or(RecordError::MissingMatch)?;
                    entry.open.acked = true;
                    entry.opened = Some(opened.clone());
                    entry.queued_waiting = false;
                    tx.save(id, &entry).await?;
                    tx.commit().await?;
                    return Ok(opened);
                }
                Ok(Ok(response))
                    if (400..500).contains(&response.status)
                        && response.status != 408
                        && response.status != 429 =>
                {
                    if response.status == 409 {
                        let mut tx = self.store.begin().await?;
                        tx.delete(id).await?;
                        tx.commit().await?;
                    } else {
                        self.cancel_unknown_queue(id).await?;
                    }
                    return Err(QueuedOpenError::Rejected(response.status));
                }
                Err(_) => break,
                _ => {}
            }
            if tokio::time::timeout_at(deadline.into(), tokio::time::sleep(delay))
                .await
                .is_err()
            {
                break;
            }
            delay = (delay * 2).min(Duration::from_secs(300));
        }
        self.cancel_unknown_queue(id).await?;
        Err(QueuedOpenError::Deadline)
    }

    async fn cancel_unknown_queue(&self, id: MatchRef) -> Result<(), RecordError> {
        let mut tx = self.store.begin().await?;
        let mut entry = tx.load(id).await?.ok_or(RecordError::MissingMatch)?;
        entry.queued_waiting = false;
        // Never replay a queue open after its lease. Abandon acknowledges an
        // unknown match and voids an open whose 2xx was lost.
        entry.open.acked = true;
        entry.terminal = Some(Acknowledged {
            item: Terminal::Abandon {
                reason: AbandonReason::NoContest,
            },
            acked: false,
        });
        tx.save(id, &entry).await?;
        tx.commit().await
    }

    pub async fn turn(&self, id: MatchRef, turn: TurnState) -> Result<(), ClientError> {
        let mut tx = self.store.begin().await?;
        if tx.load(id).await?.is_none() {
            return Ok(());
        }
        let key = format!("turn:{id}");
        let previous = tx.cache_get::<TurnState>(&key).await?;
        if let Some(previous) = previous {
            if previous.rev > turn.rev {
                return Ok(());
            }
            if previous.rev == turn.rev && previous != turn {
                return Err(ClientError::Transport("conflicting turn revision".into()));
            }
        }
        tx.cache_put(&key, &turn).await?;
        tx.commit().await?;
        self.best_effort(
            &format!("/internal/v1/matches/{id}/turn"),
            serde_json::to_value(turn)?,
        )
        .await
    }

    pub async fn resend_turn_snapshots(&self) -> Result<(), ClientError> {
        for (id, turn) in self.store.cached_turns().await? {
            self.best_effort(
                &format!("/internal/v1/matches/{id}/turn"),
                serde_json::to_value(turn)?,
            )
            .await?;
        }
        Ok(())
    }
    pub async fn room_request_ack(
        &self,
        id: RequestId,
        state: RoomRequestState,
    ) -> Result<(), ClientError> {
        self.best_effort(
            &format!("/internal/v1/room-requests/{id}"),
            serde_json::to_value(state)?,
        )
        .await
    }
    pub async fn presence(&self, presence: PresenceUpdate) -> Result<(), ClientError> {
        self.best_effort("/internal/v1/presence", serde_json::to_value(presence)?)
            .await
    }
    /// Persist this game's matchmaking admission flag before/after a deploy drain.
    /// Errors are returned to the caller; this is not queued or retried in the ledger.
    pub async fn set_accepting_new(&self, accepting_new: bool) -> Result<(), ClientError> {
        self.best_effort(
            "/internal/v1/accepting-new",
            json!({"accepting_new":accepting_new}),
        )
        .await
    }
    async fn best_effort(&self, path: &str, body: Value) -> Result<(), ClientError> {
        let response = self
            .transport
            .request("POST", path, Some(body))
            .await
            .map_err(ClientError::Transport)?;
        if !(200..300).contains(&response.status) {
            return Err(ClientError::Transport(format!("HTTP {}", response.status)));
        }
        Ok(())
    }

    pub async fn refresh_jwks(&self) -> Result<(), ClientError> {
        let response = self
            .transport
            .request("GET", "/.well-known/jwks.json", None)
            .await
            .map_err(ClientError::Transport)?;
        if !(200..300).contains(&response.status) {
            return Err(ClientError::Transport(format!(
                "JWKS HTTP {}",
                response.status
            )));
        }
        let _guard = self.admission_update.lock().await;
        self.verifier
            .replace_jwks(serde_json::from_value(response.body)?)?;
        self.persist_admission().await
    }

    pub async fn refresh_bots(&self) -> Result<Vec<BotProfile>, ClientError> {
        let response = self
            .transport
            .request("GET", "/internal/v1/bots", None)
            .await
            .map_err(ClientError::Transport)?;
        if !(200..300).contains(&response.status) {
            return Err(ClientError::Transport(format!(
                "bots HTTP {}",
                response.status
            )));
        }
        let bots: Vec<BotProfile> = serde_json::from_value(response.body)?;
        self.store.cache_put("bots", &bots).await?;
        Ok(bots)
    }

    pub async fn bots(&self) -> Result<Vec<BotProfile>, ClientError> {
        Ok(self.store.cache_get("bots").await?.unwrap_or_default())
    }

    pub async fn apply_event(&self, envelope: EventEnvelope, now: i64) -> Result<(), ClientError> {
        let _guard = self.admission_update.lock().await;
        let applied = self.verifier.apply_event(&envelope, now);
        if applied.is_err() {
            self.persist_admission().await?;
        }
        if applied? {
            if matches!(envelope.event, AccountsEvent::KeysChanged { .. }) {
                self.refresh_keys.notify_one();
            }
            let _ = self.events.send(envelope);
            self.persist_admission().await?;
        }
        Ok(())
    }

    async fn persist_admission(&self) -> Result<(), ClientError> {
        if let Err(error) = self
            .store
            .cache_put("admission", &self.verifier.state()?)
            .await
        {
            self.verifier.require_snapshot()?;
            return Err(error.into());
        }
        Ok(())
    }

    pub async fn poll_health(&self) {
        let started = unix_now();
        let successful = matches!(
            tokio::time::timeout(
                Duration::from_secs(5),
                self.transport.request("GET", "/internal/v1/health", None)
            )
            .await,
            Ok(Ok(WireResponse {
                status: 200..=299,
                ..
            }))
        );
        let now = unix_now();
        if let Ok(mut health) = self.health.lock() {
            health.observe_poll(started, now, successful);
        }
        let intervals = self.unavailability(now);
        if let Err(error) = self
            .store
            .cache_put("accounts_unavailability", &intervals)
            .await
        {
            tracing::error!(%error, "accounts clock accounting could not be persisted");
            if let Ok(mut health) = self.health.lock() {
                health.require_recovery(now);
            }
        }
    }

    /// Own this handle for the server lifetime. Dropping it stops all tasks.
    #[must_use]
    pub fn start(&self) -> BackgroundTasks {
        let (shutdown, rx) = watch::channel(false);
        let delivery = self.clone();
        let delivery_task = spawn_until_shutdown(rx.clone(), async move {
            loop {
                if let Err(error) = delivery.deliver_once(unix_now()).await {
                    tracing::error!(%error, "accounts delivery failed");
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        let health = self.clone();
        let health_task = spawn_until_shutdown(rx.clone(), async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(10));
            loop {
                ticker.tick().await;
                health.poll_health().await;
                if let Err(error) = health.store.record_alive(unix_now()).await {
                    tracing::error!(%error, "server heartbeat could not be persisted");
                    if let Ok(mut state) = health.health.lock() {
                        state.require_recovery(unix_now());
                    }
                }
            }
        });
        let cache = self.clone();
        let cache_task = spawn_until_shutdown(rx.clone(), async move {
            let mut last_attempt = None::<Instant>;
            loop {
                if last_attempt.is_none_or(|last| last.elapsed() >= Duration::from_secs(60)) {
                    let _ = cache.refresh_jwks().await;
                    let _ = cache.refresh_bots().await;
                    last_attempt = Some(Instant::now());
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3600)) => {},
                    _ = cache.refresh_keys.notified() => {
                        if let Some(last) = last_attempt {
                            tokio::time::sleep(Duration::from_secs(60).saturating_sub(last.elapsed())).await;
                        }
                    }
                }
            }
        });
        let client = self.clone();
        let event_task = spawn_until_shutdown(rx.clone(), async move {
            loop {
                let state = client.verifier.state().ok();
                let cursor = state.filter(|s| !s.needs_snapshot).and_then(|s| s.seq);
                match client.transport.events(cursor).await {
                    Ok(mut stream) => {
                        client.resend_turns.notify_one();
                        let fresh = tokio::time::sleep(SNAPSHOT_EVERY);
                        tokio::pin!(fresh);
                        loop {
                            let envelope = tokio::select! {
                                next = stream.next() => next,
                                () = &mut fresh => None,
                            };
                            let Some(envelope) = envelope else { break };
                            match envelope {
                                Ok(envelope) => {
                                    if let Err(error) =
                                        client.apply_event(envelope, unix_now()).await
                                    {
                                        tracing::warn!(%error, "accounts event requires reconciliation");
                                        break;
                                    }
                                }
                                Err(error) => {
                                    tracing::warn!(%error, "accounts event stream failed");
                                    let _guard = client.admission_update.lock().await;
                                    let _ = client.verifier.require_snapshot();
                                    let _ = client.persist_admission().await;
                                    break;
                                }
                            }
                        }
                    }
                    Err(error) => tracing::warn!(%error, "accounts event connection failed"),
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        let turns = self.clone();
        let turn_task = spawn_until_shutdown(rx, async move {
            loop {
                if let Err(error) = turns.resend_turn_snapshots().await {
                    tracing::warn!(%error, "accounts turn resync failed");
                }
                turns.resend_turns.notified().await;
            }
        });
        BackgroundTasks {
            shutdown,
            tasks: vec![
                delivery_task,
                health_task,
                cache_task,
                event_task,
                turn_task,
            ],
        }
    }
}

pub struct BackgroundTasks {
    shutdown: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for BackgroundTasks {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn spawn_until_shutdown(
    mut shutdown: watch::Receiver<bool>,
    work: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! { _ = shutdown.changed() => {}, _ = work => {} }
    })
}

pub fn delivery_request(
    id: MatchRef,
    item: &DeliveryItem,
) -> Result<(&'static str, String, Value), serde_json::Error> {
    let root = format!("/internal/v1/matches/{id}");
    Ok(match item {
        DeliveryItem::Open(open) => ("PUT", root, serde_json::to_value(open)?),
        DeliveryItem::Outcome(outcome) => (
            "POST",
            format!("{root}/seat-outcomes"),
            serde_json::to_value(outcome)?,
        ),
        DeliveryItem::Terminal(Terminal::Result(result)) => (
            "POST",
            format!("{root}/result"),
            json!({ "payload": result }),
        ),
        DeliveryItem::Terminal(Terminal::Abandon { reason }) => (
            "POST",
            format!("{root}/abandon"),
            json!({ "reason": reason }),
        ),
    })
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_comments_crlf_multiline_and_monotonic_cursor_encoding() {
        assert!(parse_sse(b": keepalive").unwrap().is_none());
        let frame = b"id: 42\r\nevent: accounts\r\ndata: {\"type\":\"CancelRoom\",\r\ndata: \"request_id\":\"00000000-0000-0000-0000-000000000001\"}";
        let envelope = parse_sse(frame).unwrap().unwrap();
        assert_eq!(envelope.seq, 42);
        assert!(matches!(envelope.event, AccountsEvent::CancelRoom { .. }));
        assert!(parse_sse(b"id: 3\ndata: {\"seq\":4}").is_err());
        assert_eq!(sse_boundary(b": ping\r\n\r\ndata: 1\n\n"), Some((6, 4)));
        assert!(parse_sse(b"data: malformed").is_err());
    }
}
