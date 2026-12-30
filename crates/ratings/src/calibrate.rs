//! Batch penalized-likelihood fitting, independent of any game engine.
use crate::{rating::logistic, Error, ALGORITHM_VERSION};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Model {
    Glicko2,
    WengLin,
    Pandemic,
}

impl Model {
    pub fn prior(self) -> f64 {
        if self == Self::WengLin {
            25.0
        } else {
            1500.0
        }
    }
    pub fn prior_width(self) -> f64 {
        if self == Self::WengLin {
            50.0 / 3.0
        } else {
            700.0
        }
    }
    pub fn scale(self) -> f64 {
        if self == Self::WengLin {
            2.0_f64.sqrt() * 25.0 / 6.0
        } else {
            400.0 / std::f64::consts::LN_10
        }
    }
    pub fn uncertainty_floor(self) -> f64 {
        if self == Self::WengLin {
            0.5
        } else {
            30.0
        }
    }
    pub fn display_scale(self) -> f64 {
        if self == Self::WengLin {
            40.0
        } else {
            1.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterKind {
    Bot,
    Opponent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    pub id: String,
    pub kind: ParameterKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitSpec {
    pub model: Model,
    pub parameters: Vec<Parameter>,
    pub anchor: usize,
}

/// A binomial log-likelihood term, logit = sum(coefficient * latent) / scale.
/// Multiplicities are explicit so a caller can aggregate identical games exactly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub terms: Vec<(usize, f64)>,
    pub score: f64,
    pub weight: f64,
}

pub fn duel(a: usize, b: usize, score: f64) -> Observation {
    Observation {
        terms: vec![(a, 1.0), (b, -1.0)],
        score,
        weight: 1.0,
    }
}

/// Ordered pair composite likelihood, including draws/tied ranks.
pub fn free_for_all(players: &[(usize, usize)]) -> Result<Vec<Observation>, Error> {
    if !(2..=8).contains(&players.len()) || players.iter().any(|(_, rank)| *rank == 0) {
        return invalid("FFA requires 2–8 seats and positive ranks");
    }
    Ok(players
        .iter()
        .enumerate()
        .flat_map(|(i, (a, ar))| {
            players
                .iter()
                .enumerate()
                .filter(move |(j, _)| i != *j)
                .map(move |(_, (b, br))| {
                    duel(
                        *a,
                        *b,
                        if ar < br {
                            1.0
                        } else if ar == br {
                            0.5
                        } else {
                            0.0
                        },
                    )
                })
        })
        .collect())
}

pub fn pandemic(team: &[usize], opponent: usize, won: bool) -> Result<Observation, Error> {
    if !(2..=6).contains(&team.len()) || team.contains(&opponent) {
        return invalid("invalid Pandemic team/opponent");
    }
    // Homogeneous bot teams deliberately repeat the same parameter index.
    let mut terms: Vec<_> = team.iter().map(|i| (*i, 1.0 / team.len() as f64)).collect();
    terms.push((opponent, -1.0));
    Ok(Observation {
        terms,
        score: if won { 1.0 } else { 0.0 },
        weight: 1.0,
    })
}

fn invalid<T>(message: &str) -> Result<T, Error> {
    Err(Error::InvalidCalibration(message.into()))
}

impl FitSpec {
    pub fn validate(&self) -> Result<(), Error> {
        if self.parameters.len() < 2
            || self.parameters.len() > 64
            || self.anchor >= self.parameters.len()
            || self.parameters[self.anchor].kind != ParameterKind::Bot
        {
            return invalid("invalid parameter count or anchor");
        }
        let names: BTreeSet<_> = self.parameters.iter().map(|p| &p.id).collect();
        if names.len() != self.parameters.len() || names.iter().any(|id| id.is_empty()) {
            return invalid("parameter IDs must be unique and nonempty");
        }
        let opponents = self
            .parameters
            .iter()
            .filter(|p| p.kind == ParameterKind::Opponent)
            .count();
        if (self.model == Model::Pandemic && opponents == 0)
            || (self.model != Model::Pandemic && opponents > 0)
        {
            return invalid("opponent parameters are exclusive to Pandemic");
        }
        Ok(())
    }

    fn design(&self, observations: &[Observation]) -> Result<Vec<(Vec<f64>, f64, f64)>, Error> {
        self.validate()?;
        if observations.is_empty() {
            return invalid("no observations");
        }
        observations
            .iter()
            .map(|o| {
                if !o.score.is_finite()
                    || !(0.0..=1.0).contains(&o.score)
                    || !o.weight.is_finite()
                    || o.weight <= 0.0
                {
                    return invalid("invalid score/weight");
                }
                let mut x = vec![0.0; self.parameters.len()];
                for &(id, coefficient) in &o.terms {
                    if id >= x.len() || !coefficient.is_finite() {
                        return invalid("invalid likelihood term");
                    }
                    x[id] += coefficient;
                }
                let same_strategy = x.iter().all(|v| *v == 0.0)
                    && self.model != Model::Pandemic
                    && o.terms.len() == 2
                    && o.terms[0].1 == 1.0
                    && o.terms[1].1 == -1.0;
                if x.iter().any(|v| !v.is_finite())
                    || x.iter().sum::<f64>().abs() > 1e-10
                    || (x.iter().sum::<f64>().is_nan())
                    || (!same_strategy
                        && (!x.iter().any(|v| *v > 0.0)
                            || (x.iter().filter(|v| **v > 0.0).sum::<f64>() - 1.0).abs() > 1e-10))
                {
                    return invalid("likelihood must compare normalized teams");
                }
                match self.model {
                    Model::Glicko2 | Model::WengLin => {
                        if !same_strategy && x.iter().filter(|v| **v != 0.0).count() != 2 {
                            return invalid("pairwise model requires two players");
                        }
                    }
                    Model::Pandemic => {
                        if x.iter().enumerate().any(|(i, v)| {
                            (*v > 0.0 && self.parameters[i].kind != ParameterKind::Bot)
                                || (*v < 0.0
                                    && (self.parameters[i].kind != ParameterKind::Opponent
                                        || *v != -1.0))
                        }) || x.iter().filter(|v| **v < 0.0).count() != 1
                        {
                            return invalid("Pandemic compares bot team to one opponent");
                        }
                    }
                }
                Ok((x, o.score, o.weight))
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Estimate {
    pub id: String,
    pub kind: ParameterKind,
    pub latent: f64,
    pub standard_error: f64,
    pub interval_95: [f64; 2],
    pub fixed_uncertainty: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fit {
    pub estimates: Vec<Estimate>,
    pub iterations: usize,
    pub penalized_log_likelihood: f64,
}

type DesignRow = (Vec<f64>, f64, f64);

fn softplus(x: f64) -> f64 {
    if x > 0.0 {
        x + (-x).exp().ln_1p()
    } else {
        x.exp().ln_1p()
    }
}

fn compensated_sum(values: impl Iterator<Item = f64>) -> f64 {
    let mut total = 0.0;
    let mut correction = 0.0;
    for value in values {
        let adjusted = value - correction;
        let next = total + adjusted;
        correction = (next - total) - adjusted;
        total = next;
    }
    total
}

fn objective(spec: &FitSpec, rows: &[DesignRow], theta: &[f64]) -> f64 {
    let scale = spec.model.scale();
    let ll = compensated_sum(rows.iter().map(|(x, y, weight)| {
        // Centering before the dot product preserves translation invariance.
        let z = x
            .iter()
            .zip(theta)
            .map(|(x, t)| x * (t - spec.model.prior()))
            .sum::<f64>()
            / scale;
        -weight * (y * softplus(-z) + (1.0 - y) * softplus(z))
    }));
    ll - theta
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != spec.anchor)
        .map(|(_, t)| ((t - spec.model.prior()) / spec.model.prior_width()).powi(2) / 2.0)
        .sum::<f64>()
}

fn derivatives(
    spec: &FitSpec,
    rows: &[DesignRow],
    theta: &[f64],
    free: &[usize],
) -> (Vec<f64>, Vec<Vec<f64>>) {
    let n = free.len();
    let precision = spec.model.prior_width().powi(-2);
    let mut gradient: Vec<_> = free
        .iter()
        .map(|i| -(theta[*i] - spec.model.prior()) * precision)
        .collect();
    let mut information = vec![vec![0.0; n]; n];
    for (i, row) in information.iter_mut().enumerate() {
        row[i] = precision;
    }
    let scale = spec.model.scale();
    for (x, y, weight) in rows {
        let z = x
            .iter()
            .zip(theta)
            .map(|(x, t)| x * (t - spec.model.prior()))
            .sum::<f64>()
            / scale;
        let p = logistic(z);
        for (i, &id) in free.iter().enumerate() {
            let xi = x[id] / scale;
            gradient[i] += weight * xi * (y - p);
            for (j, &jd) in free.iter().enumerate() {
                information[i][j] += weight * p * (1.0 - p) * xi * x[jd] / scale;
            }
        }
    }
    (gradient, information)
}

fn cholesky(matrix: &[Vec<f64>]) -> Result<Vec<Vec<f64>>, Error> {
    let n = matrix.len();
    let mut lower = vec![vec![0.0; n]; n];
    for i in 0..n {
        for j in 0..=i {
            let value = matrix[i][j] - (0..j).map(|k| lower[i][k] * lower[j][k]).sum::<f64>();
            if i == j {
                if !value.is_finite() || value <= 0.0 {
                    return invalid("singular/non-finite Hessian");
                }
                lower[i][j] = value.sqrt();
            } else {
                lower[i][j] = value / lower[j][j];
            }
        }
    }
    Ok(lower)
}

fn solve(lower: &[Vec<f64>], rhs: &[f64]) -> Vec<f64> {
    let n = rhs.len();
    let mut out = rhs.to_vec();
    for i in 0..n {
        out[i] = (out[i] - (0..i).map(|j| lower[i][j] * out[j]).sum::<f64>()) / lower[i][i];
    }
    for i in (0..n).rev() {
        out[i] = (out[i] - ((i + 1)..n).map(|j| lower[j][i] * out[j]).sum::<f64>()) / lower[i][i];
    }
    out
}

/// Damped full Newton–Raphson with an exact latent anchor and weak Gaussian prior.
/// The returned standard errors are diagonal entries of the inverse observed
/// information (not reciprocals of its diagonal).
pub fn fit(spec: &FitSpec, observations: &[Observation]) -> Result<Fit, Error> {
    let rows = spec.design(observations)?;
    let free: Vec<_> = (0..spec.parameters.len())
        .filter(|i| *i != spec.anchor)
        .collect();
    let mut theta = vec![spec.model.prior(); spec.parameters.len()];
    let mut iterations = 0;
    let mut converged = false;
    for iteration in 1..=100 {
        iterations = iteration;
        let (gradient, information) = derivatives(spec, &rows, &theta, &free);
        let delta = solve(&cholesky(&information)?, &gradient);
        if delta.iter().any(|v| !v.is_finite()) {
            return invalid("non-finite Newton step");
        }
        let max_step = delta.iter().map(|v| v.abs()).fold(0.0, f64::max);
        if max_step < 1e-6 {
            converged = true;
            break;
        }
        let previous = objective(spec, &rows, &theta);
        let mut step = 1.0;
        let mut accepted = false;
        for _ in 0..60 {
            let mut trial = theta.clone();
            for (i, d) in free.iter().zip(&delta) {
                trial[*i] += step * d;
            }
            let next = objective(spec, &rows, &trial);
            // At a Newton optimum the increase is quadratic in a sub-micro
            // step and may be smaller than one ULP of the summed log-loss.
            let roundoff = 32.0 * f64::EPSILON * previous.abs().max(1.0);
            if next.is_finite() && next + roundoff >= previous {
                theta = trial;
                accepted = true;
                break;
            }
            step *= 0.5;
        }
        if !accepted {
            return Err(Error::NonConvergence);
        }
        // Test the full Newton step on the next iteration: a tiny backtracked
        // step alone does not establish convergence.
    }
    if !converged {
        return Err(Error::NonConvergence);
    }
    let (_, information) = derivatives(spec, &rows, &theta, &free);
    let lower = cholesky(&information)?;
    let mut errors = vec![0.0; theta.len()];
    for (j, id) in free.iter().enumerate() {
        let mut basis = vec![0.0; free.len()];
        basis[j] = 1.0;
        errors[*id] = solve(&lower, &basis)[j].sqrt();
    }
    let estimates = spec
        .parameters
        .iter()
        .enumerate()
        .map(|(i, p)| Estimate {
            id: p.id.clone(),
            kind: p.kind,
            latent: theta[i],
            standard_error: errors[i],
            interval_95: [theta[i] - 1.96 * errors[i], theta[i] + 1.96 * errors[i]],
            fixed_uncertainty: errors[i].max(spec.model.uncertainty_floor()),
        })
        .collect();
    Ok(Fit {
        estimates,
        iterations,
        penalized_log_likelihood: objective(spec, &rows, &theta),
    })
}

pub fn predicted_score(
    spec: &FitSpec,
    estimate: &Fit,
    observation: &Observation,
) -> Result<f64, Error> {
    let rows = spec.design(std::slice::from_ref(observation))?;
    if estimate.estimates.len() != spec.parameters.len()
        || estimate
            .estimates
            .iter()
            .zip(&spec.parameters)
            .any(|(e, p)| e.id != p.id || e.kind != p.kind || !e.latent.is_finite())
    {
        return invalid("fit parameters do not match specification");
    }
    let z = rows[0]
        .0
        .iter()
        .zip(&estimate.estimates)
        .map(|(x, e)| x * (e.latent - spec.model.prior()))
        .sum::<f64>()
        / spec.model.scale();
    Ok(logistic(z))
}

/// Average composite log-loss per term, using the same ordered-pair convention
/// as fitting. Comparison to the all-equal baseline is therefore like-for-like.
pub fn held_out_log_loss(
    spec: &FitSpec,
    estimate: &Fit,
    games: &[Observation],
) -> Result<(f64, f64), Error> {
    spec.design(games)?;
    let mut loss = 0.0;
    let mut weight = 0.0;
    for game in games {
        let p = predicted_score(spec, estimate, game)?.clamp(f64::MIN_POSITIVE, 1.0 - f64::EPSILON);
        loss -= game.weight * (game.score * p.ln() + (1.0 - game.score) * (-p).ln_1p());
        weight += game.weight;
    }
    Ok((loss / weight, std::f64::consts::LN_2))
}

/// Stable small RNG, independent of a platform's standard-library RNG version.
#[derive(Debug, Clone)]
pub struct SeededLineups {
    state: u64,
}

impl SeededLineups {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize {
        let bound = n as u64;
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let x = self.next_u64();
            if x >= threshold {
                return (x % bound) as usize;
            }
        }
    }
    /// Samples strategy IDs with replacement (needed for homogeneous teams)
    /// and applies a deterministic seat rotation.
    pub fn lineup(
        &mut self,
        strategies: usize,
        players: usize,
        rotation: usize,
    ) -> Result<Vec<usize>, Error> {
        if strategies == 0 || !(2..=8).contains(&players) {
            return invalid("invalid lineup sizes");
        }
        let mut lineup: Vec<_> = (0..players).map(|_| self.below(strategies)).collect();
        lineup.rotate_left(rotation % players);
        Ok(lineup)
    }
    pub fn skyjo_lineup(
        &mut self,
        strategies: usize,
        rotation: usize,
    ) -> Result<Vec<usize>, Error> {
        let players = 2 + self.below(7);
        self.lineup(strategies, players, rotation)
    }
}

pub fn round_robin(strategies: usize, round: usize) -> Result<Vec<[usize; 2]>, Error> {
    if strategies < 2 {
        return invalid("round robin needs two strategies");
    }
    Ok((0..strategies)
        .flat_map(|a| {
            ((a + 1)..strategies).map(move |b| {
                if round.is_multiple_of(2) {
                    [a, b]
                } else {
                    [b, a]
                }
            })
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeldOutCell {
    pub id: String,
    pub games: u64,
    pub observed: f64,
    pub predicted: f64,
}

impl HeldOutCell {
    pub fn passes(&self) -> bool {
        self.games > 0
            && !self.id.is_empty()
            && probability(self.observed)
            && probability(self.predicted)
            && (self.games < 200
                || (self.observed - self.predicted).abs()
                    <= 0.03_f64.max(
                        3.0 * (self.predicted * (1.0 - self.predicted) / self.games as f64).sqrt(),
                    ))
    }
}

fn probability(p: f64) -> bool {
    p.is_finite() && (0.0..=1.0).contains(&p)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub parameter_id: String,
    pub games: u64,
    /// All quantities in display units (Weng-Lin sigma and mu deltas × 40).
    pub final_display: f64,
    pub fitted_display: f64,
    pub final_rd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recovery {
    pub parameter_id: String,
    pub truth: f64,
    pub fitted: f64,
    pub standard_error: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeedSpread {
    pub parameter_id: String,
    /// Five independently fitted latent estimates, in file.seeds order.
    pub estimates: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    pub held_out_cells: Vec<HeldOutCell>,
    pub held_out_log_loss: f64,
    pub equal_strength_log_loss: f64,
    pub probe: Probe,
    pub synthetic_recovery: Vec<Recovery>,
    pub golden_games: u64,
    pub golden_sha256: String,
    pub repeated_golden_sha256: String,
    pub seed_spreads: Vec<SeedSpread>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyWinRate {
    pub parameter_id: String,
    pub games: u64,
    /// Fractional wins (draws/shared first places may contribute fractions).
    pub wins: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CalibrationFile {
    pub format_version: u32,
    pub algo_version: String,
    pub pool: String,
    pub engine_build: String,
    pub rules_version: String,
    pub fitting_games: u64,
    pub held_out_games: u64,
    pub seeds: Vec<u64>,
    pub held_out_seed: u64,
    pub spec: FitSpec,
    pub fit: Fit,
    /// Strategies below 1% win rate remain report-only and must not be imported.
    pub excluded_strategies: Vec<String>,
    pub win_rates: Vec<StrategyWinRate>,
    pub acceptance: Acceptance,
}

/// Validates the typed acceptance evidence, not a caller-supplied "passed" flag.
/// Engine/rules checks must use the currently deployed game's values.
pub fn validate_import(
    file: &CalibrationFile,
    engine_build: &str,
    rules_version: &str,
) -> Result<(), Error> {
    file.spec.validate()?;
    let expected_model = match file.pool.as_str() {
        "stratego:1v1" | "fieldtactics:1v1" | "stratego:corr" | "fieldtactics:corr" => {
            Model::Glicko2
        }
        "skyjo:ffa"
        | "fivecrowns:ffa"
        | "fivecrowns:janet-ffa"
        | "flip7:ffa"
        | "rage:ffa"
        | "sorry:ffa4-playout" => Model::WengLin,
        "pandemic:coop" => Model::Pandemic,
        _ => return invalid("unknown rating pool"),
    };
    if file.format_version != 1
        || file.algo_version != ALGORITHM_VERSION
        || file.engine_build.is_empty()
        || file.engine_build != engine_build
        || file.rules_version.is_empty()
        || file.rules_version != rules_version
        || file.spec.model != expected_model
        || file.fitting_games == 0
        || file.held_out_games == 0
        || file.seeds.len() != 5
        || file.seeds.iter().collect::<BTreeSet<_>>().len() != 5
        || file.seeds.contains(&file.held_out_seed)
    {
        return invalid("metadata, build, model or seeds mismatch");
    }
    if file.fit.estimates.len() != file.spec.parameters.len()
        || !(1..=100).contains(&file.fit.iterations)
        || !file.fit.penalized_log_likelihood.is_finite()
        || file.fit.penalized_log_likelihood > 0.0
    {
        return invalid("invalid fit output");
    }
    let excluded: BTreeSet<_> = file.excluded_strategies.iter().collect();
    if excluded.len() != file.excluded_strategies.len() || excluded.iter().any(|s| s.is_empty()) {
        return invalid("invalid excluded strategies");
    }
    let expected_strategy_ids: BTreeSet<_> = file
        .spec
        .parameters
        .iter()
        .filter(|p| p.kind == ParameterKind::Bot)
        .map(|p| p.id.as_str())
        .chain(excluded.iter().map(|id| id.as_str()))
        .collect();
    if file.win_rates.len() != expected_strategy_ids.len()
        || file
            .win_rates
            .iter()
            .map(|r| r.parameter_id.as_str())
            .collect::<BTreeSet<_>>()
            != expected_strategy_ids
        || file.win_rates.iter().any(|r| {
            r.games == 0
                || !r.wins.is_finite()
                || r.wins < 0.0
                || r.wins > r.games as f64
                || ((r.wins / (r.games as f64) < 0.01) != excluded.contains(&r.parameter_id))
        })
    {
        return invalid("strategies below 1% win rate must be excluded and reported");
    }
    for (i, (e, p)) in file
        .fit
        .estimates
        .iter()
        .zip(&file.spec.parameters)
        .enumerate()
    {
        if e.id != p.id
            || e.kind != p.kind
            || excluded.contains(&e.id)
            || !e.latent.is_finite()
            || !e.standard_error.is_finite()
            || e.standard_error < 0.0
            || (i != file.spec.anchor && e.standard_error == 0.0)
            || (i == file.spec.anchor && e.standard_error != 0.0)
            || !e.fixed_uncertainty.is_finite()
            || (e.fixed_uncertainty - e.standard_error.max(file.spec.model.uncertainty_floor()))
                .abs()
                > 1e-10
            || e.interval_95.iter().any(|v| !v.is_finite())
            || (e.interval_95[0] - (e.latent - 1.96 * e.standard_error)).abs() > 1e-8
            || (e.interval_95[1] - (e.latent + 1.96 * e.standard_error)).abs() > 1e-8
        {
            return invalid("invalid estimate, uncertainty or interval");
        }
    }
    if file.fit.estimates[file.spec.anchor].latent != file.spec.model.prior() {
        return invalid("anchor must equal latent prior exactly");
    }
    let a = &file.acceptance;
    if a.held_out_cells.is_empty()
        || a.held_out_cells
            .iter()
            .any(|c| !c.passes() || c.games > file.held_out_games)
        || a.held_out_cells
            .iter()
            .map(|c| &c.id)
            .collect::<BTreeSet<_>>()
            .len()
            != a.held_out_cells.len()
        || !a.held_out_log_loss.is_finite()
        || a.held_out_log_loss < 0.0
        || !a.equal_strength_log_loss.is_finite()
        || (a.equal_strength_log_loss - std::f64::consts::LN_2).abs() > 1e-10
        || a.held_out_log_loss >= a.equal_strength_log_loss
    {
        return invalid("held-out acceptance failed");
    }
    let probe = &a.probe;
    let Some(estimate) = file
        .fit
        .estimates
        .iter()
        .find(|e| e.id == probe.parameter_id && e.kind == ParameterKind::Bot)
    else {
        return invalid("unknown probe bot");
    };
    let display =
        1500.0 + (estimate.latent - file.spec.model.prior()) * file.spec.model.display_scale();
    if probe.games != 400
        || !probe.final_display.is_finite()
        || !probe.fitted_display.is_finite()
        || !probe.final_rd.is_finite()
        || probe.final_rd <= 0.0
        || (probe.fitted_display - display).abs() > 0.5
        || (probe.final_display - probe.fitted_display).abs() > 2.0 * probe.final_rd
    {
        return invalid("live-path probe failed");
    }
    let parameter_ids: BTreeSet<_> = file.spec.parameters.iter().map(|p| p.id.as_str()).collect();
    let recovery_ids: BTreeSet<_> = a
        .synthetic_recovery
        .iter()
        .map(|r| r.parameter_id.as_str())
        .collect();
    if parameter_ids != recovery_ids
        || a.synthetic_recovery.len() != parameter_ids.len()
        || a.synthetic_recovery.iter().any(|r| {
            !r.truth.is_finite()
                || !r.fitted.is_finite()
                || !r.standard_error.is_finite()
                || r.standard_error < 0.0
                || (r.fitted - r.truth).abs() > 3.0 * r.standard_error
        })
    {
        return invalid("synthetic recovery failed");
    }
    let hash_valid = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if a.golden_games != 500
        || !hash_valid(&a.golden_sha256)
        || a.golden_sha256 != a.repeated_golden_sha256
    {
        return invalid("fixed-seed golden failed");
    }
    let bot_ids: BTreeSet<_> = file
        .spec
        .parameters
        .iter()
        .filter(|p| p.kind == ParameterKind::Bot)
        .map(|p| p.id.as_str())
        .collect();
    if a.seed_spreads
        .iter()
        .map(|s| s.parameter_id.as_str())
        .collect::<BTreeSet<_>>()
        != bot_ids
        || a.seed_spreads.len() != bot_ids.len()
        || a.seed_spreads.iter().any(|s| {
            s.estimates.len() != 5
                || s.estimates.iter().any(|e| !e.is_finite())
                || (s
                    .estimates
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max)
                    - s.estimates.iter().copied().fold(f64::INFINITY, f64::min))
                    * file.spec.model.display_scale()
                    > 25.0
                || (s.parameter_id == file.spec.parameters[file.spec.anchor].id
                    && s.estimates.iter().any(|e| *e != file.spec.model.prior()))
        })
    {
        return invalid("seed spread exceeds 25 display points; double game count and rerun");
    }
    Ok(())
}

pub fn import_json(
    json: &str,
    engine_build: &str,
    rules_version: &str,
) -> Result<CalibrationFile, Error> {
    let file: CalibrationFile =
        serde_json::from_str(json).map_err(|e| Error::Json(e.to_string()))?;
    validate_import(&file, engine_build, rules_version)?;
    Ok(file)
}
