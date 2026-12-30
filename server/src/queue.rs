use crate::error::{ApiError, ApiResult};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Partition {
    pub game: String,
    pub variant: String,
    pub pool: String,
    pub rated: bool,
    pub rules_version: String,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub account: Uuid,
    pub partition: Partition,
    pub rating: f64,
    pub deviation: f64,
    pub joined: DateTime<Utc>,
    pub connected: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RequestState {
    Reserved,
    Creating,
    Assigned { room_code: String },
    Started { room_code: String },
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: Uuid,
    pub partition: Partition,
    pub entries: Vec<Entry>,
    pub accepted: BTreeSet<Uuid>,
    pub state: RequestState,
    pub created: DateTime<Utc>,
    pub join_deadline: DateTime<Utc>,
}

#[derive(Default)]
pub struct Matchmaker {
    pub entries: BTreeMap<Uuid, Entry>,
    pub requests: BTreeMap<Uuid, Request>,
    pub cooldown: BTreeMap<Uuid, DateTime<Utc>>,
}

impl Matchmaker {
    pub fn enqueue(&mut self, entry: Entry, now: DateTime<Utc>) -> ApiResult<()> {
        if self.entries.contains_key(&entry.account)
            || self
                .requests
                .values()
                .any(|r| r.entries.iter().any(|e| e.account == entry.account))
        {
            return Err(ApiError::conflict("already_queued"));
        }
        if self
            .cooldown
            .get(&entry.account)
            .is_some_and(|until| *until > now)
        {
            return Err(ApiError::conflict("queue_cooldown"));
        }
        self.entries.insert(entry.account, entry);
        Ok(())
    }

    pub fn propose(&mut self, accounts: &[Uuid], now: DateTime<Utc>) -> ApiResult<Uuid> {
        let entries = accounts
            .iter()
            .map(|id| {
                self.entries
                    .get(id)
                    .cloned()
                    .ok_or_else(ApiError::not_found)
            })
            .collect::<ApiResult<Vec<_>>>()?;
        if entries.len() < 2 || entries.iter().any(|e| e.partition != entries[0].partition) {
            return Err(ApiError::bad("incompatible_queue"));
        }
        let id = Uuid::new_v4();
        for account in accounts {
            self.entries.remove(account);
        }
        self.requests.insert(
            id,
            Request {
                id,
                partition: entries[0].partition.clone(),
                entries,
                accepted: BTreeSet::new(),
                state: RequestState::Reserved,
                created: now,
                join_deadline: now + Duration::seconds(140),
            },
        );
        Ok(id)
    }

    pub fn accept(&mut self, id: Uuid, account: Uuid, now: DateTime<Utc>) -> ApiResult<bool> {
        let r = self.requests.get_mut(&id).ok_or_else(ApiError::not_found)?;
        if !matches!(r.state, RequestState::Reserved)
            || now >= r.created + Duration::seconds(20)
            || !r.entries.iter().any(|e| e.account == account)
        {
            return Err(ApiError::conflict("request_not_reserved"));
        }
        r.accepted.insert(account);
        let ready = r.accepted.len() == r.entries.len();
        if ready {
            r.state = RequestState::Creating;
            r.created = now;
            r.join_deadline = now + Duration::seconds(120);
        }
        Ok(ready)
    }

    pub fn created(
        &mut self,
        id: Uuid,
        game: &str,
        room: &str,
        now: DateTime<Utc>,
    ) -> ApiResult<()> {
        let r = self.requests.get_mut(&id).ok_or_else(ApiError::not_found)?;
        if r.partition.game != game {
            return Err(ApiError::not_found());
        }
        if matches!(&r.state, RequestState::Assigned {room_code} | RequestState::Started {room_code} if room_code==room)
        {
            return Ok(());
        }
        if !matches!(r.state, RequestState::Creating)
            || now >= r.created + Duration::seconds(15)
            || now >= r.join_deadline
        {
            return Err(ApiError::conflict("request_not_creating"));
        }
        r.state = RequestState::Assigned {
            room_code: room.into(),
        };
        Ok(())
    }

    pub fn check_open(
        &self,
        id: Uuid,
        partition: &Partition,
        accounts: &[Uuid],
        room: &str,
        now: DateTime<Utc>,
    ) -> ApiResult<()> {
        let r = self
            .requests
            .get(&id)
            .ok_or_else(|| ApiError::conflict("request_not_assigned"))?;
        let expected: BTreeSet<_> = r.entries.iter().map(|e| e.account).collect();
        let actual: BTreeSet<_> = accounts.iter().copied().collect();
        if &r.partition != partition
            || expected != actual
            || actual.len() != accounts.len()
            || now >= r.join_deadline
            || !matches!(&r.state, RequestState::Assigned {room_code} if room_code == room)
        {
            return Err(ApiError::conflict("request_not_assigned"));
        }
        Ok(())
    }

    pub fn cancel(&mut self, id: Uuid, decliner: Option<Uuid>, now: DateTime<Utc>) {
        if let Some(r) = self.requests.remove(&id) {
            if matches!(r.state, RequestState::Started { .. }) {
                self.requests.insert(id, r);
                return;
            }
            for mut e in r.entries {
                if Some(e.account) == decliner {
                    self.cooldown.insert(e.account, now + Duration::seconds(30));
                } else {
                    e.connected = now;
                    self.entries.insert(e.account, e);
                }
            }
        }
    }

    pub fn expire(&mut self, now: DateTime<Utc>) -> Vec<Uuid> {
        self.entries
            .retain(|_, e| now - e.connected <= Duration::seconds(15));
        let expired: Vec<_> = self
            .requests
            .values()
            .filter(|r| match r.state {
                RequestState::Reserved => now >= r.created + Duration::seconds(20),
                RequestState::Creating => now >= r.created + Duration::seconds(15),
                RequestState::Assigned { .. } => now >= r.join_deadline,
                RequestState::Started { .. } => false,
            })
            .map(|r| r.id)
            .collect();
        for id in &expired {
            let r = &self.requests[id];
            let expired_assignment = if matches!(r.state, RequestState::Assigned { .. }) {
                r.entries.iter().map(|e| e.account).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let missing = if matches!(r.state, RequestState::Reserved) {
                r.entries
                    .iter()
                    .filter(|e| !r.accepted.contains(&e.account))
                    .map(|e| e.account)
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            for account in &missing {
                self.cooldown.insert(*account, now + Duration::seconds(30));
            }
            self.cancel(*id, None, now);
            for account in missing {
                self.entries.remove(&account);
            }
            for account in expired_assignment {
                self.entries.remove(&account);
            }
        }
        expired
    }
}

pub fn compatible(a: &Entry, b: &Entry, now: DateTime<Utc>) -> bool {
    if a.partition != b.partition {
        return false;
    }
    let wait = (now - a.joined.min(b.joined)).num_seconds().max(0);
    if !a.partition.rated && wait >= 90 {
        return true;
    }
    let window = if ["skyjo", "fivecrowns", "flip7", "rage", "sorry"]
        .contains(&a.partition.game.as_str())
    {
        200.0 + 50.0 * (wait / 10) as f64
    } else {
        (100.0_f64.max(2.0 * a.deviation.max(b.deviation)) + 50.0 * (wait / 10) as f64).min(600.0)
    };
    (a.rating - b.rating).abs() <= window
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (Matchmaker, Vec<Uuid>, Partition, DateTime<Utc>) {
        let now = Utc::now();
        let p = Partition {
            game: "stratego".into(),
            variant: "stratego".into(),
            pool: "stratego:1v1".into(),
            rated: true,
            rules_version: "1".into(),
        };
        let ids = vec![Uuid::new_v4(), Uuid::new_v4()];
        let mut m = Matchmaker::default();
        for id in &ids {
            m.enqueue(
                Entry {
                    account: *id,
                    partition: p.clone(),
                    rating: 1500.,
                    deviation: 100.,
                    joined: now,
                    connected: now,
                },
                now,
            )
            .unwrap();
        }
        (m, ids, p, now)
    }
    #[test]
    fn delayed_request_cannot_change_new_assignment() {
        let (mut m, ids, p, now) = setup();
        let a = m.propose(&ids, now).unwrap();
        for id in &ids {
            m.accept(a, *id, now).unwrap();
        }
        m.created(a, "stratego", "AAAA", now).unwrap();
        m.cancel(a, None, now);
        let b = m.propose(&ids, now).unwrap();
        for id in &ids {
            m.accept(b, *id, now).unwrap();
        }
        m.created(b, "stratego", "BBBB", now).unwrap();
        assert!(m.check_open(a, &p, &ids, "AAAA", now).is_err());
        assert!(m.check_open(b, &p, &ids, "BBBB", now).is_ok());
        m.requests.get_mut(&b).unwrap().state = RequestState::Started {
            room_code: "BBBB".into(),
        };
        assert!(m.check_open(a, &p, &ids, "AAAA", now).is_err());
        assert!(matches!(m.requests[&b].state, RequestState::Started { .. }));
    }
    #[test]
    fn lost_created_ack_expires_without_penalty() {
        let (mut m, ids, _, now) = setup();
        let a = m.propose(&ids, now).unwrap();
        for id in &ids {
            m.accept(a, *id, now).unwrap();
        }
        assert_eq!(m.expire(now + Duration::seconds(16)), vec![a]);
        assert!(m.cooldown.is_empty());
        assert_eq!(m.entries.len(), 2);
    }
    #[test]
    fn join_deadline_and_seats_are_authoritative() {
        let (mut m, ids, p, now) = setup();
        let a = m.propose(&ids, now).unwrap();
        for id in &ids {
            m.accept(a, *id, now).unwrap();
        }
        m.created(a, "stratego", "AAAA", now).unwrap();
        assert!(
            m.check_open(a, &p, &[ids[0], Uuid::new_v4()], "AAAA", now)
                .is_err()
        );
        assert!(
            m.check_open(a, &p, &ids, "AAAA", now + Duration::seconds(120))
                .is_err()
        );
        assert!(matches!(
            m.requests[&a].state,
            RequestState::Assigned { .. }
        ));
        m.expire(now + Duration::seconds(120));
        assert!(m.requests.is_empty());
        assert!(m.entries.is_empty());
        assert!(m.cooldown.is_empty());
    }
}
