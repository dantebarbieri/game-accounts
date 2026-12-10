use crate::Error;
use serde::{Deserialize, Serialize};
use skillratings::{
    glicko2::{self, Glicko2Config, Glicko2Rating},
    weng_lin::{self, WengLinConfig, WengLinRating as NativeWengLinRating},
    MultiTeamOutcome, Outcomes,
};

pub const WEEK_SECONDS: i64 = 7 * 24 * 60 * 60;
pub const MIN_RD: f64 = 45.0;
pub const MAX_RD: f64 = 350.0;

/// Persist these alongside events so replay does not silently inherit changed
/// defaults from a future adapter or dependency version.
pub fn glicko_config() -> serde_json::Value {
    serde_json::json!({
        "initial_r":1500.0, "initial_rd":350.0, "initial_volatility":0.06,
        "tau":0.5, "convergence_tolerance":0.000001,
        "period_seconds":WEEK_SECONDS, "min_rd":MIN_RD, "max_rd":MAX_RD
    })
}

pub fn weng_lin_config() -> serde_json::Value {
    let config = WengLinConfig::new();
    serde_json::json!({
        "model":"bradley_terry_full", "initial_mu":25.0, "initial_sigma":25.0/3.0,
        "beta":config.beta, "kappa":config.uncertainty_tolerance
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlickoRating {
    pub r: f64,
    pub rd: f64,
    pub volatility: f64,
    pub games: u64,
    pub last_rated_at: Option<i64>,
}

impl Default for GlickoRating {
    fn default() -> Self {
        Self {
            r: 1500.0,
            rd: MAX_RD,
            volatility: 0.06,
            games: 0,
            last_rated_at: None,
        }
    }
}

impl GlickoRating {
    pub fn validate(&self) -> Result<(), Error> {
        if !self.r.is_finite()
            || !self.rd.is_finite()
            || self.rd <= 0.0
            || !self.volatility.is_finite()
            || self.volatility <= 0.0
        {
            return Err(Error::InvalidRating(
                "Glicko-2 values must be finite with positive width/volatility",
            ));
        }
        Ok(())
    }

    fn native(self) -> Glicko2Rating {
        Glicko2Rating {
            rating: self.r,
            deviation: self.rd,
            volatility: self.volatility,
        }
    }

    /// Read-time uncertainty: never persists decay or changes the last event time.
    pub fn displayed_rd(self, now: i64) -> Result<f64, Error> {
        self.validate()?;
        Ok(idle(self, now).deviation)
    }

    pub fn display(self) -> i64 {
        self.r.round() as i64
    }
    pub fn provisional(self, now: i64) -> Result<bool, Error> {
        Ok(self.displayed_rd(now)? > 110.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Score {
    Win,
    Draw,
    Loss,
}

impl Score {
    fn native(self) -> Outcomes {
        match self {
            Self::Win => Outcomes::WIN,
            Self::Draw => Outcomes::DRAW,
            Self::Loss => Outcomes::LOSS,
        }
    }
    pub fn opposite(self) -> Self {
        match self {
            Self::Win => Self::Loss,
            Self::Draw => Self::Draw,
            Self::Loss => Self::Win,
        }
    }
}

fn idle(rating: GlickoRating, at: i64) -> Glicko2Rating {
    let mut native = rating.native();
    let periods = rating
        .last_rated_at
        .map_or(0, |last| at.saturating_sub(last).max(0) / WEEK_SECONDS);
    // Break at the cap: even hostile timestamps cannot force an unbounded loop.
    for period in 0..periods {
        if native.deviation >= MAX_RD {
            break;
        }
        // A mathematically equivalent batched tail bounds work for pathological
        // timestamps/volatilities; ordinary event histories use exact crate steps.
        if period == 10_000 {
            let phi = native.deviation / 173.7178;
            native.deviation = (phi.hypot(native.volatility * ((periods - period) as f64).sqrt())
                * 173.7178)
                .min(MAX_RD);
            break;
        }
        let next = glicko2::decay_deviation(&native);
        if next.deviation == native.deviation {
            break;
        }
        native = next;
    }
    native
}

fn after(
    before: GlickoRating,
    native: Glicko2Rating,
    ended_at: i64,
) -> Result<GlickoRating, Error> {
    let result = GlickoRating {
        r: native.rating,
        rd: native.deviation.clamp(MIN_RD, MAX_RD),
        volatility: native.volatility,
        games: before
            .games
            .checked_add(1)
            .ok_or(Error::InvalidRating("game count overflow"))?,
        last_rated_at: Some(
            before
                .last_rated_at
                .map_or(ended_at, |last| last.max(ended_at)),
        ),
    };
    result.validate()?;
    Ok(result)
}

/// Computes both sides from the same before-state. Fixed anchors are not decayed
/// and are returned bit-for-bit unchanged, including their counters.
pub fn update_glicko(
    a: GlickoRating,
    b: GlickoRating,
    a_score: Score,
    ended_at: i64,
    a_fixed: bool,
    b_fixed: bool,
) -> Result<(GlickoRating, GlickoRating), Error> {
    a.validate()?;
    b.validate()?;
    if (!a_fixed && !(MIN_RD..=MAX_RD).contains(&a.rd))
        || (!b_fixed && !(MIN_RD..=MAX_RD).contains(&b.rd))
    {
        return Err(Error::InvalidRating("human RD must be in [45, 350]"));
    }
    let aa = if a_fixed {
        a.native()
    } else {
        idle(a, ended_at)
    };
    let bb = if b_fixed {
        b.native()
    } else {
        idle(b, ended_at)
    };
    let (a_new, b_new) = glicko2::glicko2(&aa, &bb, &a_score.native(), &Glicko2Config::new());
    Ok((
        if a_fixed {
            a
        } else {
            after(a, a_new, ended_at)?
        },
        if b_fixed {
            b
        } else {
            after(b, b_new, ended_at)?
        },
    ))
}

/// Zero-uncertainty expectation shared with the calibration likelihood.
pub fn glicko_expectation(rating_difference: f64) -> f64 {
    logistic(rating_difference * std::f64::consts::LN_10 / 400.0)
}

pub fn expected_glicko(a: GlickoRating, b: GlickoRating) -> Result<(f64, f64), Error> {
    a.validate()?;
    b.validate()?;
    Ok(glicko2::expected_score(&a.native(), &b.native()))
}

pub(crate) fn logistic(x: f64) -> f64 {
    if x >= 0.0 {
        1.0 / (1.0 + (-x).exp())
    } else {
        let exp = x.exp();
        exp / (1.0 + exp)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WengLinRating {
    pub mu: f64,
    pub sigma: f64,
    pub games: u64,
    pub last_rated_at: Option<i64>,
}

impl Default for WengLinRating {
    fn default() -> Self {
        Self {
            mu: 25.0,
            sigma: 25.0 / 3.0,
            games: 0,
            last_rated_at: None,
        }
    }
}

impl WengLinRating {
    pub fn validate(self) -> Result<(), Error> {
        if !self.mu.is_finite() || !self.sigma.is_finite() || self.sigma <= 0.0 {
            return Err(Error::InvalidRating(
                "Weng-Lin values must be finite with positive sigma",
            ));
        }
        Ok(())
    }
    pub fn display(self) -> i64 {
        (1500.0 + 40.0 * (self.mu - 25.0)).round() as i64
    }
    pub fn provisional(self) -> bool {
        self.sigma > 2.5
    }
    pub fn leaderboard_key(self) -> f64 {
        self.mu - 3.0 * self.sigma
    }
}

pub fn weng_lin_expectation(mu_difference: f64) -> f64 {
    logistic(mu_difference / (2.0_f64.sqrt() * (25.0 / 6.0)))
}

pub fn expected_weng_lin(a: WengLinRating, b: WengLinRating) -> Result<(f64, f64), Error> {
    a.validate()?;
    b.validate()?;
    Ok(weng_lin::expected_score(
        &NativeWengLinRating {
            rating: a.mu,
            uncertainty: a.sigma,
        },
        &NativeWengLinRating {
            rating: b.mu,
            uncertainty: b.sigma,
        },
        &WengLinConfig::new(),
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankedPlayer {
    pub rating: WengLinRating,
    pub place: usize,
    pub fixed: bool,
}

/// One-person teams, Bradley-Terry full pairing; returned in input seat order.
pub fn update_weng_lin(
    players: &[RankedPlayer],
    ended_at: i64,
) -> Result<Vec<WengLinRating>, Error> {
    if !(2..=8).contains(&players.len()) {
        return Err(Error::InvalidParticipants("FFA requires 2–8 players"));
    }
    for p in players {
        p.rating.validate()?;
        if p.place == 0 || p.place > players.len() {
            return Err(Error::InvalidResult("placement outside seat range"));
        }
    }
    let teams: Vec<_> = players
        .iter()
        .map(|p| {
            [NativeWengLinRating {
                rating: p.rating.mu,
                uncertainty: p.rating.sigma,
            }]
        })
        .collect();
    let ranked: Vec<_> = teams
        .iter()
        .zip(players)
        .map(|(team, p)| (team.as_slice(), MultiTeamOutcome::new(p.place)))
        .collect();
    let updated = weng_lin::weng_lin_multi_team(&ranked, &WengLinConfig::new());
    players
        .iter()
        .zip(updated)
        .map(|(p, next)| {
            if p.fixed {
                return Ok(p.rating);
            }
            let next = WengLinRating {
                mu: next[0].rating,
                sigma: next[0].uncertainty,
                games: p
                    .rating
                    .games
                    .checked_add(1)
                    .ok_or(Error::InvalidRating("game count overflow"))?,
                last_rated_at: Some(
                    p.rating
                        .last_rated_at
                        .map_or(ended_at, |last| last.max(ended_at)),
                ),
            };
            next.validate()?;
            Ok(next)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamPlayer {
    pub rating: GlickoRating,
    pub fixed: bool,
}

/// Pandemic: each human plays the same team-vs-game expectation, retaining
/// their own uncertainty and volatility. Team means use pre-game latent means.
pub fn update_pandemic(
    team: &[TeamPlayer],
    opponent: GlickoRating,
    won: bool,
    ended_at: i64,
) -> Result<Vec<GlickoRating>, Error> {
    if !(2..=6).contains(&team.len()) {
        return Err(Error::InvalidParticipants("Pandemic requires 2–6 seats"));
    }
    opponent.validate()?;
    for p in team {
        p.rating.validate()?;
    }
    let mean = team
        .iter()
        .map(|p| p.rating.r / team.len() as f64)
        .sum::<f64>();
    if !mean.is_finite() {
        return Err(Error::InvalidRating("team mean overflow"));
    }
    team.iter()
        .map(|p| {
            if p.fixed {
                return Ok(p.rating);
            }
            let adjusted = GlickoRating {
                r: opponent.r - (mean - p.rating.r),
                ..opponent
            };
            update_glicko(
                p.rating,
                adjusted,
                if won { Score::Win } else { Score::Loss },
                ended_at,
                false,
                true,
            )
            .map(|(human, _)| human)
        })
        .collect()
}

pub fn leaderboard_eligible(games: u64, last_rated_at: Option<i64>, now: i64, fixed: bool) -> bool {
    !fixed
        && games >= 10
        && last_rated_at.is_some_and(|last| now.saturating_sub(last).max(0) <= 30 * 24 * 60 * 60)
}
