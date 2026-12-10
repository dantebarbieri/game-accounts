//! Pure, deterministic ratings and calibration. Timestamps are Unix seconds;
//! storage, authentication and transactional event ordering belong to the caller.
//!
//! ```rust
//! use game_ratings::{update_glicko, GlickoRating, Score};
//! let human = GlickoRating::default();
//! let bot = GlickoRating { r: 1700.0, rd: 30.0, ..Default::default() };
//! let (after, unchanged_bot) =
//!     update_glicko(human, bot, Score::Win, 1_700_000_000, false, true)?;
//! assert!(after.r > human.r);
//! assert_eq!(unchanged_bot, bot);
//! # Ok::<(), game_ratings::Error>(())
//! ```
//!
//! Persist [`ALGORITHM_VERSION`], [`glicko_config`] / [`weng_lin_config`], and
//! fixed participant values with every rating event. Replay events in their
//! persisted sequence order, never sorted by their possibly-late end times.
//!
//! [`calibrate`] accepts engine-independent observations for duels, ordered
//! pairwise FFA outcomes and Pandemic teams. Its Newton fit is calibration-only;
//! live paths always discard fixed participants' updates. A format-v1
//! [`calibrate::CalibrationFile`] contains the specification, estimates and
//! numeric acceptance evidence. [`calibrate::import_json`] checks this evidence
//! and the deployed build/rules before the caller writes anything to storage.
//! A trusted calibration runner remains responsible for actually running game
//! engines, producing honest evidence/replay bundles and doubling its budget
//! when five-seed spread exceeds 25 display points. No game engines or database
//! access are included in this library.

pub mod calibrate;
pub mod rating;
pub mod results;

pub use rating::*;

/// Persist this version alongside every rating event.
pub const ALGORITHM_VERSION: &str = "skillratings-0.29.3/adapter-1";

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum Error {
    #[error("invalid rating: {0}")]
    InvalidRating(&'static str),
    #[error("invalid participants: {0}")]
    InvalidParticipants(&'static str),
    #[error("invalid result: {0}")]
    InvalidResult(&'static str),
    #[error("invalid calibration: {0}")]
    InvalidCalibration(String),
    #[error("calibration did not converge")]
    NonConvergence,
    #[error("invalid JSON: {0}")]
    Json(String),
}
