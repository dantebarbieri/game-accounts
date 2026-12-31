//! Public links to finished replays. Contract: `docs/replay-links.md`.
//!
//! The game decides who may share (a seated account in a finished game) and
//! builds the public copy; this module keeps the links.
use crate::{auth::TokenVerifier, protocol::*, store::RecordError, AccountsClient, Store};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sqlx::Row;
use std::collections::BTreeMap;

/// Hex digits in a token: 160 random bits. Hex survives being read aloud,
/// typed or found in the middle of a message.
pub const SHARE_TOKEN_LEN: usize = 40;

/// Response headers for `GET /api/shared/{token}`, including its errors, and
/// for the page at `/shared/{token}`.
pub const SHARED_HEADERS: [(&str, &str); 4] = [
    ("cache-control", "no-store"),
    ("referrer-policy", "no-referrer"),
    ("x-content-type-options", "nosniff"),
    ("x-robots-tag", "noindex, nofollow, noarchive"),
];

/// One player's link to one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayShare {
    pub token: String,
    pub local_ref: MatchRef,
    pub account_id: AccountId,
}

/// Body of `GET`, `POST` and `DELETE /api/replays/{local_ref}/share`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareState {
    /// Path on the game's own server, without `/{game}`, or null while this player is not sharing.
    pub url: Option<String>,
}

impl From<Option<ReplayShare>> for ShareState {
    fn from(share: Option<ReplayShare>) -> Self {
        Self {
            url: share.map(|s| s.path()),
        }
    }
}

/// Body of `GET /api/shares`: all of the caller's active links.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareList {
    /// The same `url` as in [`ShareState`], by `local_ref`.
    pub shares: BTreeMap<MatchRef, String>,
}

impl From<Vec<ReplayShare>> for ShareList {
    fn from(shares: Vec<ReplayShare>) -> Self {
        Self {
            shares: shares.iter().map(|s| (s.local_ref, s.path())).collect(),
        }
    }
}

impl ReplayShare {
    /// The link's path on the game's own server.
    fn path(&self) -> String {
        format!("/shared/{}", self.token)
    }
}

impl Store {
    /// All of the account's active links in this game's store.
    pub async fn replay_shares(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<ReplayShare>, RecordError> {
        let rows =
            sqlx::query(&self.sql("SELECT token,local_ref FROM replay_shares WHERE account_id=?"))
                .bind(account_id.to_string())
                .fetch_all(self.pool())
                .await?;
        rows.iter()
            .map(|r| {
                Ok(ReplayShare {
                    token: r.try_get("token")?,
                    local_ref: r
                        .try_get::<String, _>("local_ref")?
                        .parse()
                        .map_err(|_| RecordError::Invalid("stored replay share"))?,
                    account_id,
                })
            })
            .collect()
    }

    /// The account's active link to this game.
    pub async fn replay_share(
        &self,
        local_ref: MatchRef,
        account_id: AccountId,
    ) -> Result<Option<ReplayShare>, RecordError> {
        let row = sqlx::query(
            &self.sql("SELECT token FROM replay_shares WHERE local_ref=? AND account_id=?"),
        )
        .bind(local_ref.to_string())
        .bind(account_id.to_string())
        .fetch_optional(self.pool())
        .await?;
        row.map(|r| {
            Ok(ReplayShare {
                token: r.try_get("token")?,
                local_ref,
                account_id,
            })
        })
        .transpose()
    }

    /// Turn the account's link on, or return the one that is on already. The
    /// caller has checked that the game is over and the account played in it.
    pub async fn share_replay(
        &self,
        local_ref: MatchRef,
        account_id: AccountId,
        now: i64,
    ) -> Result<ReplayShare, RecordError> {
        // Another request may turn it off in between.
        for _ in 0..3 {
            sqlx::query(&self.sql("INSERT INTO replay_shares(token,local_ref,account_id,created_at) VALUES(?,?,?,?) ON CONFLICT(local_ref,account_id) DO NOTHING"))
                .bind(new_token())
                .bind(local_ref.to_string())
                .bind(account_id.to_string())
                .bind(now)
                .execute(self.pool())
                .await?;
            if let Some(share) = self.replay_share(local_ref, account_id).await? {
                return Ok(share);
            }
        }
        Err(RecordError::Conflict)
    }

    /// Turn the account's link off for good. Other players' links stay on.
    pub async fn stop_sharing_replay(
        &self,
        local_ref: MatchRef,
        account_id: AccountId,
    ) -> Result<(), RecordError> {
        sqlx::query(&self.sql("DELETE FROM replay_shares WHERE local_ref=? AND account_id=?"))
            .bind(local_ref.to_string())
            .bind(account_id.to_string())
            .execute(self.pool())
            .await?;
        Ok(())
    }
}

impl AccountsClient {
    /// The game behind a public link. `None` for a token that is malformed,
    /// unknown or turned off, or whose owner's account was deleted or suspended.
    /// Uses only what is stored here, so it works while Accounts is down.
    pub async fn shared_replay(&self, token: &str) -> Result<Option<ReplayShare>, RecordError> {
        let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if token.len() != SHARE_TOKEN_LEN || !token.bytes().all(hex) {
            return Ok(None);
        }
        let store = self.store();
        let row =
            sqlx::query(&store.sql("SELECT local_ref,account_id FROM replay_shares WHERE token=?"))
                .bind(token)
                .fetch_optional(store.pool())
                .await?;
        let Some(row) = row else { return Ok(None) };
        let id = |column: &str| {
            row.try_get::<String, _>(column)?
                .parse()
                .map_err(|_| RecordError::Invalid("stored replay share"))
        };
        let share = ReplayShare {
            token: token.to_owned(),
            local_ref: id("local_ref")?,
            account_id: id("account_id")?,
        };
        Ok(owner_active(self.verifier(), share.account_id).then_some(share))
    }
}

/// Accounts lists every deleted or suspended account in each snapshot, and the
/// list is kept across restarts. Without any list yet, nobody is known to be active.
fn owner_active(verifier: &TokenVerifier, account: AccountId) -> bool {
    verifier
        .state()
        .is_ok_and(|s| s.seq.is_some() && !s.suspended_accounts.contains(&account))
}

fn new_token() -> String {
    let mut bytes = [0u8; SHARE_TOKEN_LEN / 2];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A seat as [`shared_names`] sees it, in seat order.
#[derive(Debug, Clone, Copy)]
pub struct SharedSeat<'a> {
    pub name: &'a str,
    /// The person sharing, or a seat only a computer played. A seat that a
    /// computer took over from a person is still that person's.
    pub public: bool,
}

/// Names for the public copy: public ones as they are, and "Player 2" for the
/// person in the second seat. A made-up name never matches another one.
pub fn shared_names(seats: &[SharedSeat<'_>]) -> Vec<String> {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let mut names: Vec<Option<String>> = seats
        .iter()
        .map(|s| s.public.then(|| s.name.to_owned()))
        .collect();
    for i in 0..names.len() {
        if names[i].is_some() {
            continue;
        }
        let number = i + 1;
        let free = std::iter::once(format!("Player {number}"))
            .chain((1..).map(|n| format!("Player {number} ({n})")))
            .find(|name| !names.iter().flatten().any(|taken| same(taken, name)));
        names[i] = free;
    }
    names.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_people_are_named_by_seat_without_collisions() {
        let seat = |name, public| SharedSeat { name, public };
        assert_eq!(
            shared_names(&[seat("Ann", true), seat("Ben", false), seat("Mia", true)]),
            ["Ann", "Player 2", "Mia"]
        );
        assert_eq!(
            shared_names(&[
                seat("Ben", false),
                seat("Cleo", false),
                seat("player 2 ", true),
                seat("Player 2 (1)", true),
                seat("Player 2", false),
            ]),
            [
                "Player 1",
                "Player 2 (2)",
                "player 2 ",
                "Player 2 (1)",
                "Player 5"
            ]
        );
    }

    #[test]
    fn tokens_are_long_lowercase_hex_and_never_repeat() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), SHARE_TOKEN_LEN);
        assert!(a
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        assert_ne!(a, b);
    }
}
