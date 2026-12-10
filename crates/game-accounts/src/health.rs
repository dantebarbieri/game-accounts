use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Health {
    Unknown,
    Up,
    Failing { since: i64 },
    Degraded { since: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unavailability {
    pub from_at: i64,
    pub to_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct HealthMachine {
    state: Health,
    last_success: Option<i64>,
    failures: u32,
    intervals: Vec<Unavailability>,
}

impl HealthMachine {
    pub fn new(started_at: i64) -> Self {
        Self {
            state: Health::Unknown,
            last_success: None,
            failures: 0,
            intervals: vec![Unavailability {
                from_at: started_at,
                to_at: None,
            }],
        }
    }

    pub fn with_history(started_at: i64, mut intervals: Vec<Unavailability>) -> Self {
        if intervals.last().is_none_or(|i| i.to_at.is_some()) {
            intervals.push(Unavailability {
                from_at: started_at,
                to_at: None,
            });
        }
        Self {
            state: Health::Unknown,
            last_success: None,
            failures: 0,
            intervals,
        }
    }

    pub fn require_recovery(&mut self, now: i64) {
        if self.intervals.last().is_none_or(|i| i.to_at.is_some()) {
            self.intervals.push(Unavailability {
                from_at: now,
                to_at: None,
            });
        }
        self.state = Health::Unknown;
        self.last_success = None;
    }

    pub fn observe_poll(&mut self, started_at: i64, completed_at: i64, successful: bool) {
        if successful && completed_at.saturating_sub(started_at) <= 5 && completed_at >= started_at
        {
            if let Some(interval) = self.intervals.last_mut().filter(|i| i.to_at.is_none()) {
                interval.to_at = Some(completed_at.max(interval.from_at));
            }
            self.last_success = Some(completed_at);
            self.failures = 0;
            self.state = Health::Up;
        } else {
            self.failures = self.failures.saturating_add(1);
            let since = match self.intervals.last().filter(|i| i.to_at.is_none()) {
                Some(i) => i.from_at,
                None => {
                    self.intervals.push(Unavailability {
                        from_at: started_at,
                        to_at: None,
                    });
                    started_at
                }
            };
            self.state = if self.failures >= 3 {
                Health::Degraded { since }
            } else {
                Health::Failing { since }
            };
        }
    }

    pub fn status(&mut self, now: i64) -> Health {
        if self
            .last_success
            .is_some_and(|last| now.saturating_sub(last) >= 25)
        {
            if self.intervals.last().is_none_or(|i| i.to_at.is_some()) {
                self.intervals.push(Unavailability {
                    from_at: self.last_success.unwrap().saturating_add(25),
                    to_at: None,
                });
            }
            self.state = Health::Unknown;
        }
        self.state
    }

    pub fn penalties_allowed(&mut self, now: i64) -> bool {
        self.status(now) == Health::Up
    }

    pub fn intervals(&mut self, now: i64) -> &[Unavailability] {
        self.status(now);
        &self.intervals
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockCredit {
    pub credited_secs: i64,
    pub deadline: i64,
}

/// Credit the union of server, accounts and quiesce intervals, clipped to this
/// turn. Persist the returned values with the game's clock-adjusted action.
pub fn clock_credit(
    turn_started_at: i64,
    period_secs: i64,
    now: i64,
    intervals: &[Unavailability],
) -> ClockCredit {
    let mut spans: Vec<_> = intervals
        .iter()
        .filter_map(|i| {
            let from = i.from_at.max(turn_started_at);
            let to = i.to_at.unwrap_or(now).min(now);
            (to > from).then_some((from, to))
        })
        .collect();
    spans.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (from, to) in spans {
        if let Some(previous) = merged.last_mut().filter(|p| from <= p.1) {
            previous.1 = previous.1.max(to);
        } else {
            merged.push((from, to));
        }
    }
    let credited_secs = merged.iter().fold(0_i64, |sum, (from, to)| {
        sum.saturating_add(to.saturating_sub(*from))
    });
    let mut deadline = turn_started_at
        .saturating_add(period_secs.max(0))
        .saturating_add(credited_secs);
    for interval in intervals {
        if let Some(closed_at) = interval
            .to_at
            .filter(|to| *to >= turn_started_at && *to <= now && *to >= interval.from_at)
        {
            deadline = deadline.max(closed_at.saturating_add(12 * 60 * 60));
        }
    }
    ClockCredit {
        credited_secs,
        deadline,
    }
}
