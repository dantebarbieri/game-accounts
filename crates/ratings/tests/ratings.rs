use game_ratings::*;
use proptest::prelude::*;
use skillratings::glicko2::{self, Glicko2Config, Glicko2Rating};
use skillratings::Outcomes;

fn close(a: f64, b: f64, tolerance: f64) {
    assert!((a - b).abs() <= tolerance, "{a} != {b}");
}

#[test]
fn published_glickman_rating_period() {
    let player = Glicko2Rating {
        rating: 1500.0,
        deviation: 200.0,
        volatility: 0.06,
    };
    let opponents = [
        (
            Glicko2Rating {
                rating: 1400.0,
                deviation: 30.0,
                volatility: 0.06,
            },
            Outcomes::WIN,
        ),
        (
            Glicko2Rating {
                rating: 1550.0,
                deviation: 100.0,
                volatility: 0.06,
            },
            Outcomes::LOSS,
        ),
        (
            Glicko2Rating {
                rating: 1700.0,
                deviation: 300.0,
                volatility: 0.06,
            },
            Outcomes::LOSS,
        ),
    ];
    let after = glicko2::glicko2_rating_period(&player, &opponents, &Glicko2Config::new());
    close(after.rating, 1464.06, 0.01);
    close(after.deviation, 151.52, 0.01);
    close(after.volatility, 0.05999, 0.00001);
}

#[test]
fn monotonic_delayed_and_minute_apart_no_idle_inflation() {
    let before = GlickoRating {
        rd: 100.0,
        last_rated_at: Some(1_000),
        ..Default::default()
    };
    let opponent = GlickoRating {
        rd: 30.0,
        ..Default::default()
    };
    let (a, fixed) = update_glicko(before, opponent, Score::Win, 1_060, false, true).unwrap();
    assert_eq!(fixed, opponent);
    let (late, _) = update_glicko(before, opponent, Score::Win, 900, false, true).unwrap();
    assert_eq!(late.last_rated_at, Some(1_000));
    assert_eq!(a.r.to_bits(), late.r.to_bits());
    assert_eq!(a.rd.to_bits(), late.rd.to_bits());
    let native = glicko2::glicko2(
        &Glicko2Rating {
            rating: before.r,
            deviation: before.rd,
            volatility: before.volatility,
        },
        &Glicko2Rating {
            rating: opponent.r,
            deviation: opponent.rd,
            volatility: opponent.volatility,
        },
        &Outcomes::WIN,
        &Glicko2Config::new(),
    )
    .0;
    assert_eq!(a.r.to_bits(), native.rating.to_bits());
    assert_eq!(a.rd.to_bits(), native.deviation.to_bits());
}

#[test]
fn three_idle_weeks_and_read_time_decay_are_exact_and_capped() {
    let rating = GlickoRating {
        rd: 100.0,
        last_rated_at: Some(0),
        ..Default::default()
    };
    let mut native = Glicko2Rating {
        rating: 1500.0,
        deviation: 100.0,
        volatility: 0.06,
    };
    for _ in 0..3 {
        native = glicko2::decay_deviation(&native);
    }
    let decayed = rating.displayed_rd(3 * WEEK_SECONDS + 1).unwrap();
    assert_eq!(native.deviation.to_bits(), decayed.to_bits());
    let opponent = GlickoRating::default();
    let next = update_glicko(rating, opponent, Score::Win, 3 * WEEK_SECONDS, false, true)
        .unwrap()
        .0;
    let expected = glicko2::glicko2(
        &native,
        &Glicko2Rating::default(),
        &Outcomes::WIN,
        &Glicko2Config::new(),
    )
    .0;
    assert_eq!(expected.rating.to_bits(), next.r.to_bits());
    assert_eq!(rating.displayed_rd(i64::MAX).unwrap(), 350.0);
    assert_eq!(rating.displayed_rd(-1).unwrap(), 100.0);
    assert_eq!(rating.last_rated_at, Some(0));
}

#[test]
fn event_replay_is_byte_identical_and_fixed_anchors_never_change() {
    let replay = || {
        let mut r = GlickoRating::default();
        let anchor = GlickoRating {
            r: 1700.0,
            rd: 30.0,
            ..Default::default()
        };
        for (i, end) in [10, 70, 2_000_000, 900, 2_000_060].into_iter().enumerate() {
            let (after, fixed) = update_glicko(
                r,
                anchor,
                if i % 2 == 0 { Score::Win } else { Score::Loss },
                end,
                false,
                true,
            )
            .unwrap();
            assert_eq!(anchor, fixed);
            r = after;
        }
        serde_json::to_vec(&r).unwrap()
    };
    assert_eq!(replay(), replay());
}

#[test]
fn openskill_bradley_terry_full_golden_vectors() {
    // OpenSkill Python 6.1.3, BradleyTerryFull(mu=25,sigma=25/3,beta=25/6,
    // kappa=1e-6,tau=0). Generated independently, not using this Rust wrapper.
    let vectors: &[(&[usize], &[f64], f64)] = &[
        (
            &[1, 2],
            &[27.63523138347365, 22.36476861652635],
            8.065506316323548,
        ),
        (
            &[1, 2, 2, 4],
            &[32.90569415042095, 25.0, 25.0, 17.09430584957905],
            7.5012190693964005,
        ),
        (
            &[1, 1, 3, 4, 4, 6, 7, 8],
            &[
                40.8113883008419,
                40.8113883008419,
                32.90569415042095,
                25.0,
                25.0,
                17.09430584957905,
                11.82384308263175,
                6.55338031568445,
            ],
            6.220938699578909,
        ),
    ];
    for &(ranks, means, sigma) in vectors {
        let players: Vec<_> = ranks
            .iter()
            .map(|rank| RankedPlayer {
                rating: Default::default(),
                place: *rank,
                fixed: false,
            })
            .collect();
        let after = update_weng_lin(&players, 1).unwrap();
        for (result, &mean) in after.iter().zip(means) {
            close(result.mu, mean, 1e-10);
            close(result.sigma, sigma, 1e-10);
        }
    }
}

#[test]
fn weng_lin_fixed_rows_and_unsorted_seat_order() {
    let players = [
        RankedPlayer {
            rating: WengLinRating::default(),
            place: 2,
            fixed: false,
        },
        RankedPlayer {
            rating: WengLinRating {
                sigma: 0.5,
                ..Default::default()
            },
            place: 1,
            fixed: true,
        },
    ];
    let after = update_weng_lin(&players, 5).unwrap();
    assert_eq!(after[1], players[1].rating);
    assert!(after[0].mu < players[0].rating.mu);
    assert_eq!(after[0].last_rated_at, Some(5));
}

#[test]
fn pandemic_equal_uncertainties_mean_equal_steps_and_bots_are_frozen() {
    let team = [
        TeamPlayer {
            rating: GlickoRating {
                r: 1200.0,
                rd: 80.0,
                ..Default::default()
            },
            fixed: false,
        },
        TeamPlayer {
            rating: GlickoRating {
                r: 1800.0,
                rd: 80.0,
                ..Default::default()
            },
            fixed: false,
        },
        TeamPlayer {
            rating: GlickoRating {
                r: 1500.0,
                rd: 30.0,
                ..Default::default()
            },
            fixed: true,
        },
    ];
    let opponent = GlickoRating {
        r: 1700.0,
        rd: 30.0,
        ..Default::default()
    };
    let after = update_pandemic(&team, opponent, true, 100).unwrap();
    close(
        after[0].r - team[0].rating.r,
        after[1].r - team[1].rating.r,
        1e-10,
    );
    assert_eq!(team[2].rating, after[2]);
    assert!(after[0].r > team[0].rating.r);
    assert!(after[1].r > team[1].rating.r);
}

#[test]
fn display_prior_leaderboard_and_provisional_boundaries() {
    assert_eq!(GlickoRating::default().display(), 1500);
    assert_eq!(WengLinRating::default().display(), 1500);
    assert!(WengLinRating::default().provisional());
    assert!(!WengLinRating {
        sigma: 2.5,
        ..Default::default()
    }
    .provisional());
    assert!(leaderboard_eligible(10, Some(0), 30 * 86400, false));
    assert!(!leaderboard_eligible(10, Some(0), 30 * 86400 + 1, false));
    assert!(!leaderboard_eligible(10, Some(0), 1, true));
    assert!(!leaderboard_eligible(9, Some(0), 1, false));
}

#[test]
fn nonfinite_and_empty_inputs_fail_instead_of_polluting_ratings() {
    let invalid = GlickoRating {
        r: f64::NAN,
        ..Default::default()
    };
    assert!(update_glicko(invalid, Default::default(), Score::Win, 0, false, false).is_err());
    assert!(update_weng_lin(&[], 0).is_err());
    assert!(update_pandemic(&[], Default::default(), true, 0).is_err());
}

#[test]
fn fixed_calibration_uncertainty_can_exceed_human_rd_cap() {
    let anchor = GlickoRating {
        rd: 500.0,
        ..Default::default()
    };
    let (_, unchanged) =
        update_glicko(Default::default(), anchor, Score::Win, 0, false, true).unwrap();
    assert_eq!(unchanged, anchor);
    assert!(update_glicko(anchor, Default::default(), Score::Win, 0, false, true).is_err());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]
    #[test]
    fn glicko_monotonic_and_bounded(
        r in 700.0..2300.0, opponent in 700.0..2300.0, rd in 45.0..350.0,
        opp_rd in 30.0..350.0, weeks in 0_i64..100,
    ) {
        let a = GlickoRating { r, rd, last_rated_at: Some(0), ..Default::default() };
        let b = GlickoRating { r: opponent, rd: opp_rd, ..Default::default() };
        let win = update_glicko(a,b,Score::Win,weeks * WEEK_SECONDS,false,true).unwrap().0;
        let loss = update_glicko(a,b,Score::Loss,weeks * WEEK_SECONDS,false,true).unwrap().0;
        prop_assert!(win.r >= r && loss.r <= r);
        prop_assert!((45.0..=350.0).contains(&win.rd));
        prop_assert!((45.0..=350.0).contains(&loss.rd));
    }

    #[test]
    fn pandemic_equal_steps_and_win_monotonic(
        a in 1000.0..2000.0, b in 1000.0..2000.0,
        opponent in 1000.0..2000.0, rd in 45.0..350.0,
        volatility in 0.03..0.1,
    ) {
        let team = [a,b].map(|r| TeamPlayer {
            rating: GlickoRating { r, rd, volatility, ..Default::default() }, fixed: false,
        });
        let result = update_pandemic(&team, GlickoRating { r: opponent, rd: 30.0, ..Default::default() }, true, 0).unwrap();
        prop_assert!(result[0].r >= a && result[1].r >= b);
        prop_assert!(((result[0].r-a) - (result[1].r-b)).abs() < 1e-8);
    }
}
