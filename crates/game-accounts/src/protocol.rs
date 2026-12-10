//! Wire DTOs shared by accounts and game servers. Rust timestamps are Unix
//! seconds; match/event HTTP timestamps serialize as RFC3339, JWT times numeric.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub type AccountId = Uuid;
pub type SessionId = Uuid;
pub type MatchRef = Uuid;
pub type RequestId = Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    Full,
    Guest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessClaims {
    pub iss: String,
    pub sub: AccountId,
    pub sid: SessionId,
    pub aud: String,
    pub kind: AccountKind,
    pub name: String,
    pub flag: Option<String>,
    pub iat: i64,
    pub exp: i64,
    pub kv: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    pub kid: String,
    pub kty: String,
    pub crv: String,
    pub x: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchSource {
    Queue,
    Room,
    Seek,
    Challenge,
    Backfill,
    RatedBots,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeControl {
    Realtime { turn_secs: u32 },
    Correspondence { days: u8 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub seat: u16,
    pub account_id: AccountId,
    #[serde(default)]
    pub bot: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenMatch {
    pub local_ref: MatchRef,
    pub pool: String,
    pub rules_version: String,
    pub source: MatchSource,
    pub request_id: Option<RequestId>,
    pub room_code: String,
    pub seats: Vec<Seat>,
    pub time_control: TimeControl,
    #[serde(default)]
    pub rated: bool,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    pub rated_at_open: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    Finished,
    Resign,
    Disconnect,
    Timeout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatOutcome {
    pub seat: u16,
    pub kind: OutcomeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<u16>,
    #[serde(with = "timestamp")]
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub seat: u16,
    pub place: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatchResult {
    pub placements: Vec<Placement>,
    #[serde(with = "timestamp")]
    pub ended_at: i64,
    pub duration_secs: u64,
    pub moves: u64,
    /// Pandemic requires `{"won": bool, "difficulty": string}`.
    #[serde(default, alias = "stats")]
    pub extra: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbandonReason {
    Unrecoverable,
    NoContest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
pub enum Terminal {
    Result(MatchResult),
    Abandon { reason: AbandonReason },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnState {
    pub rev: u64,
    pub to_move: Vec<u16>,
    #[serde(default, with = "optional_timestamp")]
    pub deadline: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RoomRequestState {
    Created { room_code: String },
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceUpdate {
    pub account_id: AccountId,
    pub state: String,
    pub room_code: Option<String>,
    pub joinable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotProfile {
    pub strategy: String,
    pub strategy_version: String,
    pub account_id: AccountId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedSession {
    pub sid: SessionId,
    #[serde(with = "timestamp")]
    pub until: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomStart {
    OnJoin,
    Immediate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum AccountsEvent {
    Snapshot {
        revoked_sids: Vec<RevokedSession>,
        suspended_accounts: Vec<AccountId>,
        keys: Jwks,
    },
    CreateRoom {
        request_id: RequestId,
        seats: Vec<Seat>,
        pool: String,
        rules_version: String,
        #[serde(default)]
        variant: String,
        #[serde(default)]
        rated: bool,
        time_control: TimeControl,
        start: RoomStart,
        #[serde(default, with = "optional_timestamp")]
        join_deadline: Option<i64>,
    },
    CancelRoom {
        request_id: RequestId,
    },
    Revoked {
        sid: SessionId,
        #[serde(with = "timestamp")]
        until: i64,
    },
    Suspended {
        account_id: AccountId,
    },
    Unsuspended {
        account_id: AccountId,
    },
    KeysChanged {
        removed: Vec<String>,
    },
    ProfileChanged {
        account_id: AccountId,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        flag: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventEnvelope {
    /// Zero on supplemental SSE frames without an id. Such events do not
    /// advance the persisted cursor, and may be redelivered on reconnect.
    pub seq: u64,
    #[serde(flatten)]
    pub event: AccountsEvent,
}

pub(crate) mod timestamp {
    use chrono::{DateTime, SecondsFormat, Utc};
    use serde::{de::Error, Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(value: &i64, serializer: S) -> Result<S::Ok, S::Error> {
        let date = DateTime::<Utc>::from_timestamp(*value, 0)
            .ok_or_else(|| serde::ser::Error::custom("timestamp out of range"))?;
        serializer.serialize_str(&date.to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub fn parse<E: Error>(value: Value) -> Result<i64, E> {
        if let Some(seconds) = value.as_i64() {
            return Ok(seconds);
        }
        let text = value
            .as_str()
            .ok_or_else(|| E::custom("timestamp must be RFC3339 or Unix seconds"))?;
        DateTime::parse_from_rfc3339(text)
            .map(|date| date.timestamp())
            .map_err(E::custom)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
        parse(Value::deserialize(deserializer)?)
    }
}

mod optional_timestamp {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(value: &Option<i64>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => super::timestamp::serialize(value, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<i64>, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if value.is_null() {
            return Ok(None);
        }
        super::timestamp::parse(value).map(Some)
    }
}
