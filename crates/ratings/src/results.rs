//! Structural validation and eligibility are deliberately separate. An ineligible
//! result remains a valid result to ingest. Day-bound counts are supplied by storage.
use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pool {
    FieldTactics,
    Stratego,
    FieldTacticsCorrespondence,
    StrategoCorrespondence,
    Skyjo,
    SorryPlayOut,
    Pandemic,
}

impl Pool {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FieldTactics => "fieldtactics:1v1",
            Self::Stratego => "stratego:1v1",
            Self::FieldTacticsCorrespondence => "fieldtactics:corr",
            Self::StrategoCorrespondence => "stratego:corr",
            Self::Skyjo => "skyjo:ffa",
            Self::SorryPlayOut => "sorry:ffa4-playout",
            Self::Pandemic => "pandemic:coop",
        }
    }
    pub fn seat_count_valid(self, n: usize) -> bool {
        match self {
            Self::Skyjo => (2..=8).contains(&n),
            Self::SorryPlayOut => n == 4,
            Self::Pandemic => (2..=6).contains(&n),
            _ => n == 2,
        }
    }
    pub fn correspondence(self) -> bool {
        matches!(
            self,
            Self::FieldTacticsCorrespondence | Self::StrategoCorrespondence
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind {
    Full,
    Guest,
    LegacyUnclaimed,
    Bot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenSeat {
    pub seat: u16,
    pub account_id: String,
    pub kind: AccountKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Queue,
    Room,
    Seek,
    Challenge,
    Backfill,
    RatedVsBots,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IneligibleReason {
    NotRatedMode,
    HumanNotFull,
    MixedBots,
    PairCap,
    BotCap,
    TooShort,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Eligibility {
    pub eligible: bool,
    pub reasons: Vec<IneligibleReason>,
}

impl Eligibility {
    fn from_reasons(reasons: Vec<IneligibleReason>) -> Self {
        Self {
            eligible: reasons.is_empty(),
            reasons,
        }
    }
}

fn validate_seats(pool: Pool, seats: &[FrozenSeat]) -> Result<(), Error> {
    if !pool.seat_count_valid(seats.len()) {
        return Err(Error::InvalidParticipants("wrong seat count for pool"));
    }
    let mut ids = BTreeMap::new();
    let mut indices = BTreeSet::new();
    for seat in seats {
        let duplicate = ids
            .insert(&seat.account_id, seat.kind)
            .is_some_and(|kind| kind != AccountKind::Bot || seat.kind != AccountKind::Bot);
        if seat.account_id.is_empty() || duplicate || !indices.insert(seat.seat) {
            return Err(Error::InvalidParticipants(
                "duplicate seat/account or empty account",
            ));
        }
    }
    Ok(())
}

pub fn open_eligibility(
    pool: Pool,
    source: Source,
    rated_requested: bool,
    seats: &[FrozenSeat],
) -> Result<Eligibility, Error> {
    validate_seats(pool, seats)?;
    let humans = seats.iter().filter(|s| s.kind != AccountKind::Bot).count();
    let bots = seats.len() - humans;
    let mut reasons = Vec::new();
    if seats
        .iter()
        .any(|s| !matches!(s.kind, AccountKind::Full | AccountKind::Bot))
    {
        reasons.push(IneligibleReason::HumanNotFull);
    }
    let mode_ok = rated_requested
        && humans > 0
        && if pool == Pool::Pandemic {
            source == Source::Room
        } else if pool.correspondence() {
            source == Source::Seek && bots == 0
        } else {
            match source {
                Source::Queue => bots == 0,
                Source::RatedVsBots => humans == 1 && bots > 0,
                _ => false,
            }
        };
    if !mode_ok {
        reasons.push(IneligibleReason::NotRatedMode);
    }
    if pool != Pool::Pandemic && bots > 0 && (humans != 1 || source != Source::RatedVsBots) {
        reasons.push(IneligibleReason::MixedBots);
    }
    Ok(Eligibility::from_reasons(reasons))
}

#[derive(Debug, Clone, Copy)]
pub struct FinalizationContext {
    /// Highest count for any human-vs-human pair in the match, UTC day/pool scoped.
    pub previous_pair_games_today: u32,
    /// Highest count for a human in explicit Rated-vs-bots mode, UTC day/pool scoped.
    pub previous_bot_games_today: u32,
    pub vs_bots: bool,
    pub has_human_opponents: bool,
    pub has_forfeit: bool,
    pub duration_secs: u64,
    pub moves: u64,
    pub minimum_duration_secs: u64,
    pub minimum_moves: u64,
}

pub fn final_eligibility(open: &Eligibility, ctx: FinalizationContext) -> Eligibility {
    let mut reasons = open.reasons.clone();
    if !open.eligible && reasons.is_empty() {
        reasons.push(IneligibleReason::NotRatedMode);
    }
    if ctx.has_human_opponents && ctx.previous_pair_games_today >= 3 {
        reasons.push(IneligibleReason::PairCap);
    }
    if ctx.vs_bots && ctx.previous_bot_games_today >= 10 {
        reasons.push(IneligibleReason::BotCap);
    }
    if !ctx.has_forfeit
        && (ctx.duration_secs < ctx.minimum_duration_secs || ctx.moves < ctx.minimum_moves)
    {
        reasons.push(IneligibleReason::TooShort);
    }
    reasons.dedup();
    Eligibility::from_reasons(reasons)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SeatOutcomeKind {
    Finished { place: usize },
    Resign,
    Disconnect,
    Timeout,
}

impl SeatOutcomeKind {
    pub fn is_forfeit(self) -> bool {
        !matches!(self, Self::Finished { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeatOutcome {
    pub seat: u16,
    pub outcome: SeatOutcomeKind,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    pub seat: u16,
    pub place: usize,
}

fn outcome_map(
    pool: Pool,
    seats: &[FrozenSeat],
    outcomes: &[SeatOutcome],
) -> Result<BTreeMap<u16, SeatOutcome>, Error> {
    validate_seats(pool, seats)?;
    let mut map = BTreeMap::new();
    let mut locked = BTreeSet::new();
    for o in outcomes {
        if !seats.iter().any(|s| s.seat == o.seat) || map.insert(o.seat, *o).is_some() {
            return Err(Error::InvalidResult("unknown or duplicate outcome seat"));
        }
        if pool == Pool::Pandemic {
            return Err(Error::InvalidResult("Pandemic has no individual outcomes"));
        }
        if let SeatOutcomeKind::Finished { place } = o.outcome {
            if pool != Pool::SorryPlayOut
                || place == 0
                || place > seats.len()
                || !locked.insert(place)
            {
                return Err(Error::InvalidResult("invalid locked placement"));
            }
        }
    }
    if locked.iter().copied().ne(1..=locked.len()) {
        return Err(Error::InvalidResult("locked places must form a prefix"));
    }
    Ok(map)
}

/// Competition ranks (1,1,3), except Sorry's final played-out result must be unique.
/// A synthesized result may tie unresolved Sorry seats.
pub fn validate_placements(
    pool: Pool,
    seats: &[FrozenSeat],
    outcomes: &[SeatOutcome],
    placements: &[Placement],
    synthesized: bool,
) -> Result<(), Error> {
    if pool == Pool::Pandemic {
        return Err(Error::InvalidResult(
            "Pandemic reports a team win/loss, not placements",
        ));
    }
    let map = outcome_map(pool, seats, outcomes)?;
    if placements.len() != seats.len() {
        return Err(Error::InvalidResult("missing seats"));
    }
    let mut result = BTreeMap::new();
    let mut ranks = BTreeMap::<usize, usize>::new();
    for p in placements {
        if !seats.iter().any(|s| s.seat == p.seat) || result.insert(p.seat, p.place).is_some() {
            return Err(Error::InvalidResult("unknown or duplicate result seat"));
        }
        *ranks.entry(p.place).or_default() += 1;
    }
    let mut expected = 1;
    for (rank, count) in ranks {
        if rank != expected {
            return Err(Error::InvalidResult("non-competition placement ranks"));
        }
        if pool == Pool::SorryPlayOut && !synthesized && count != 1 {
            return Err(Error::InvalidResult(
                "Sorry Play Out requires unique final places",
            ));
        }
        expected += count;
    }
    for seat in seats {
        if let Some(o) = map.get(&seat.seat) {
            if let SeatOutcomeKind::Finished { place } = o.outcome {
                if result[&seat.seat] != place {
                    return Err(Error::InvalidResult("locked placement changed"));
                }
            }
        }
    }
    for a in seats {
        for b in seats {
            let ao = map.get(&a.seat);
            let bo = map.get(&b.seat);
            let af = ao.is_some_and(|o| o.outcome.is_forfeit());
            let bf = bo.is_some_and(|o| o.outcome.is_forfeit());
            if ao.is_some_and(|o| matches!(o.outcome, SeatOutcomeKind::Finished { .. }))
                && !bo.is_some_and(|o| matches!(o.outcome, SeatOutcomeKind::Finished { .. }))
                && result[&a.seat] >= result[&b.seat]
            {
                return Err(Error::InvalidResult(
                    "unresolved seat ranked above or tied with locked finish",
                ));
            }
            if af && !bf && result[&a.seat] <= result[&b.seat] {
                return Err(Error::InvalidResult(
                    "forfeiter ranked above or tied with non-forfeiter",
                ));
            }
            if af && bf && ao.unwrap().at < bo.unwrap().at && result[&a.seat] <= result[&b.seat] {
                return Err(Error::InvalidResult("earlier forfeiter must rank last"));
            }
        }
    }
    Ok(())
}

/// None means abandon without a forfeit: caller must void, not manufacture losses.
/// Simultaneous forfeits tie; seat number never becomes an arbitrary tie breaker.
pub fn synthesize_abandon(
    pool: Pool,
    seats: &[FrozenSeat],
    outcomes: &[SeatOutcome],
) -> Result<Option<Vec<Placement>>, Error> {
    let map = outcome_map(pool, seats, outcomes)?;
    if !outcomes.iter().any(|o| o.outcome.is_forfeit()) {
        return Ok(None);
    }
    let locked = outcomes
        .iter()
        .filter(|o| matches!(o.outcome, SeatOutcomeKind::Finished { .. }))
        .count();
    let unresolved = seats.iter().filter(|s| !map.contains_key(&s.seat)).count();
    let mut forfeits: Vec<_> = outcomes.iter().filter(|o| o.outcome.is_forfeit()).collect();
    forfeits.sort_by_key(|o| std::cmp::Reverse(o.at));
    let mut ranks = BTreeMap::new();
    let mut next = locked + unresolved + 1;
    let mut i = 0;
    while i < forfeits.len() {
        let end = forfeits[i..]
            .iter()
            .take_while(|o| o.at == forfeits[i].at)
            .count()
            + i;
        for o in &forfeits[i..end] {
            ranks.insert(o.seat, next);
        }
        next += end - i;
        i = end;
    }
    let placements = seats
        .iter()
        .map(|s| Placement {
            seat: s.seat,
            place: match map.get(&s.seat) {
                Some(SeatOutcome {
                    outcome: SeatOutcomeKind::Finished { place },
                    ..
                }) => *place,
                Some(_) => ranks[&s.seat],
                None => locked + 1,
            },
        })
        .collect::<Vec<_>>();
    validate_placements(pool, seats, outcomes, &placements, true)?;
    Ok(Some(placements))
}

/// Canonical UTF-8 JSON with recursively sorted object keys. Arrays preserve
/// order: callers must normalize seat arrays before hashing if their protocol
/// treats array order as insignificant. This is not RFC 8785 number normalization.
pub fn canonical_json(value: &Value) -> Result<Vec<u8>, Error> {
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let ordered: BTreeMap<_, _> =
                    map.iter().map(|(k, v)| (k.clone(), sorted(v))).collect();
                Value::Object(ordered.into_iter().collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_vec(&sorted(value)).map_err(|e| Error::Json(e.to_string()))
}

pub fn canonical_hash(value: &Value) -> Result<[u8; 32], Error> {
    Ok(Sha256::digest(canonical_json(value)?).into())
}
