use game_ratings::{calibrate::*, *};

fn spec(model: Model) -> FitSpec {
    FitSpec {
        model,
        anchor: 0,
        parameters: vec![
            Parameter {
                id: "default".into(),
                kind: ParameterKind::Bot,
            },
            Parameter {
                id: "strong".into(),
                kind: ParameterKind::Bot,
            },
            Parameter {
                id: "weak".into(),
                kind: ParameterKind::Bot,
            },
        ],
    }
}

fn uniform(rng: &mut SeededLineups) -> f64 {
    (rng.next_u64() >> 11) as f64 / (1_u64 << 53) as f64
}

fn synthetic_duels(spec: &FitSpec, truth: &[f64], games: usize, seed: u64) -> Vec<Observation> {
    let pairs = round_robin(truth.len(), 0).unwrap();
    let mut rng = SeededLineups::new(seed);
    (0..games)
        .map(|i| {
            let [a, b] = pairs[i % pairs.len()];
            let p = if spec.model == Model::WengLin {
                weng_lin_expectation(truth[a] - truth[b])
            } else {
                glicko_expectation(truth[a] - truth[b])
            };
            duel(a, b, if uniform(&mut rng) < p { 1.0 } else { 0.0 })
        })
        .collect()
}

#[test]
fn synthetic_glicko_recovery_exact_anchor_and_heldout_improvement() {
    let spec = spec(Model::Glicko2);
    let truth = [1500.0, 1700.0, 1300.0];
    let games = synthetic_duels(&spec, &truth, 6000, 29);
    let result = fit(&spec, &games).unwrap();
    assert_eq!(result.estimates[0].latent.to_bits(), 1500_f64.to_bits());
    for (estimate, truth) in result.estimates.iter().zip(truth) {
        assert!(
            (estimate.latent - truth).abs() <= 3.0 * estimate.standard_error,
            "{estimate:?} vs {truth}"
        );
        assert!(estimate.fixed_uncertainty >= 30.0);
    }
    let held = synthetic_duels(&spec, &truth, 2000, 71);
    let (model, baseline) = held_out_log_loss(&spec, &result, &held).unwrap();
    assert!(model < baseline);
}

#[test]
fn weng_lin_ties_and_ordered_pair_likelihood_recover_parameters() {
    let spec = spec(Model::WengLin);
    let truth = [25.0, 30.0, 20.0];
    let games = synthetic_duels(&spec, &truth, 6000, 15);
    let result = fit(&spec, &games).unwrap();
    assert_eq!(result.estimates[0].latent, 25.0);
    for (estimate, truth) in result.estimates.iter().zip(truth) {
        assert!((estimate.latent - truth).abs() <= 3.0 * estimate.standard_error);
        assert!(estimate.fixed_uncertainty >= 0.5);
    }
    let ties = free_for_all(&[(0, 1), (1, 2), (2, 2)]).unwrap();
    assert_eq!(ties.len(), 6);
    assert_eq!(ties.iter().filter(|o| o.score == 0.5).count(), 2);
    // Two seats using the same strategy contribute a constant likelihood.
    let homogeneous = free_for_all(&[(0, 1), (0, 2)]).unwrap();
    let homogeneous_fit = fit(&spec, &homogeneous).unwrap();
    assert!(homogeneous_fit.estimates.iter().all(|e| e.latent == 25.0));
}

#[test]
fn pandemic_joint_fit_includes_homogeneous_and_mixed_teams() {
    let spec = FitSpec {
        model: Model::Pandemic,
        anchor: 0,
        parameters: vec![
            Parameter {
                id: "heuristic".into(),
                kind: ParameterKind::Bot,
            },
            Parameter {
                id: "rollout".into(),
                kind: ParameterKind::Bot,
            },
            Parameter {
                id: "intro-2".into(),
                kind: ParameterKind::Opponent,
            },
            Parameter {
                id: "standard-2".into(),
                kind: ParameterKind::Opponent,
            },
        ],
    };
    let truth = [1500.0, 1700.0, 1400.0, 1800.0];
    let lineups: &[&[usize]] = &[&[0, 0], &[0, 1], &[1, 1]];
    let mut rng = SeededLineups::new(25);
    let mut observations = Vec::new();
    for i in 0..12000 {
        let team = lineups[i % 3];
        let opponent = 2 + i % 2;
        let mean = team.iter().map(|id| truth[*id]).sum::<f64>() / team.len() as f64;
        let win = uniform(&mut rng) < glicko_expectation(mean - truth[opponent]);
        observations.push(pandemic(team, opponent, win).unwrap());
    }
    let result = fit(&spec, &observations).unwrap();
    for (estimate, truth) in result.estimates.iter().zip(truth) {
        assert!(
            (estimate.latent - truth).abs() <= 3.0 * estimate.standard_error,
            "{estimate:?} vs {truth}"
        );
    }
}

#[test]
fn weak_prior_keeps_always_winning_or_disconnected_bots_finite() {
    let spec = spec(Model::Glicko2);
    let games = vec![Observation {
        weight: 10_000.0,
        ..duel(1, 0, 1.0)
    }];
    let result = fit(&spec, &games).unwrap();
    assert!(result.estimates[1].latent.is_finite());
    assert!(result.estimates[1].latent > 2000.0);
    // The unused parameter is pinned only by the weak Gaussian regularizer.
    assert_eq!(result.estimates[2].latent, 1500.0);
    assert!((result.estimates[2].standard_error - 700.0).abs() < 1e-8);
}

#[test]
fn seeded_500_game_fit_and_lineups_are_byte_identical() {
    let run = || {
        let s = spec(Model::Glicko2);
        let games = synthetic_duels(&s, &[1500.0, 1650.0, 1350.0], 500, 7);
        serde_json::to_vec(&fit(&s, &games).unwrap()).unwrap()
    };
    assert_eq!(run(), run());
    let reference: Fit = serde_json::from_slice(&run()).unwrap();
    for (estimate, mean) in
        reference
            .estimates
            .iter()
            .zip([1500.0, 1646.763704671861, 1353.236295328139])
    {
        assert!((estimate.latent - mean).abs() < 1e-8);
    }
    assert!((reference.estimates[1].standard_error - 24.909259616342382).abs() < 1e-8);
    assert!((reference.penalized_log_likelihood - -275.9538148496365).abs() < 1e-8);
    let mut a = SeededLineups::new(33);
    let mut b = SeededLineups::new(33);
    for rotation in 0..500 {
        let left = a.skyjo_lineup(4, rotation).unwrap();
        assert!((2..=8).contains(&left.len()));
        assert_eq!(left, b.skyjo_lineup(4, rotation).unwrap());
    }
    let forward = round_robin(4, 0).unwrap();
    let backward = round_robin(4, 1).unwrap();
    assert_eq!(forward.len(), 6);
    for (a, b) in forward.iter().zip(backward) {
        assert_eq!([a[1], a[0]], b);
    }
}

#[test]
fn live_path_probe_400_games_against_fitted_fixed_anchor() {
    let spec = FitSpec {
        parameters: spec(Model::Glicko2).parameters[..2].to_vec(),
        ..spec(Model::Glicko2)
    };
    let truth = [1500.0, 1680.0];
    let result = fit(&spec, &synthetic_duels(&spec, &truth, 10_000, 20)).unwrap();
    let fitted = result.estimates[1].latent;
    let anchor = GlickoRating {
        rd: 30.0,
        ..Default::default()
    };
    let mut human = GlickoRating::default();
    let mut rng = SeededLineups::new(927);
    for ended in 0..400 {
        let score = if uniform(&mut rng) < glicko_expectation(fitted - anchor.r) {
            Score::Win
        } else {
            Score::Loss
        };
        human = update_glicko(human, anchor, score, ended, false, true)
            .unwrap()
            .0;
    }
    assert!(
        (human.r - fitted).abs() <= 2.0 * human.rd,
        "{human:?} vs fitted={fitted}"
    );
}

fn valid_file() -> CalibrationFile {
    let spec = FitSpec {
        parameters: spec(Model::Glicko2).parameters[..2].to_vec(),
        ..spec(Model::Glicko2)
    };
    let result = fit(
        &spec,
        &[Observation {
            weight: 1000.0,
            ..duel(1, 0, 0.75)
        }],
    )
    .unwrap();
    let strong = result.estimates[1].latent;
    let acceptance = Acceptance {
        held_out_cells: vec![HeldOutCell {
            id: "default:strong".into(),
            games: 1000,
            observed: 0.75,
            predicted: 0.75,
        }],
        held_out_log_loss: 0.56,
        equal_strength_log_loss: std::f64::consts::LN_2,
        probe: Probe {
            parameter_id: "strong".into(),
            games: 400,
            final_display: strong,
            fitted_display: strong,
            final_rd: 45.0,
        },
        synthetic_recovery: result
            .estimates
            .iter()
            .map(|e| Recovery {
                parameter_id: e.id.clone(),
                truth: e.latent,
                fitted: e.latent,
                standard_error: e.standard_error,
            })
            .collect(),
        golden_games: 500,
        golden_sha256: "a".repeat(64),
        repeated_golden_sha256: "a".repeat(64),
        seed_spreads: result
            .estimates
            .iter()
            .map(|e| SeedSpread {
                parameter_id: e.id.clone(),
                estimates: vec![e.latent; 5],
            })
            .collect(),
    };
    CalibrationFile {
        format_version: 1,
        algo_version: ALGORITHM_VERSION.into(),
        pool: "stratego:1v1".into(),
        engine_build: "deployed-sha".into(),
        rules_version: "7".into(),
        fitting_games: 10000,
        held_out_games: 2000,
        seeds: vec![1, 2, 3, 4, 5],
        held_out_seed: 99,
        spec,
        fit: result,
        excluded_strategies: vec!["random".into()],
        win_rates: vec![
            StrategyWinRate {
                parameter_id: "default".into(),
                games: 1000,
                wins: 250.0,
            },
            StrategyWinRate {
                parameter_id: "strong".into(),
                games: 1000,
                wins: 750.0,
            },
            StrategyWinRate {
                parameter_id: "random".into(),
                games: 1000,
                wins: 5.0,
            },
        ],
        acceptance,
    }
}

#[test]
fn acceptance_format_roundtrips_and_rejects_build_or_rules_mismatch() {
    let file = valid_file();
    validate_import(&file, "deployed-sha", "7").unwrap();
    let json = serde_json::to_string(&file).unwrap();
    assert_eq!(import_json(&json, "deployed-sha", "7").unwrap(), file);
    assert!(import_json(&json, "different-sha", "7").is_err());
    assert!(import_json(&json, "deployed-sha", "8").is_err());
    assert!(import_json(
        &json.replace(
            "\"format_version\":1",
            "\"format_version\":1,\"passed\":true"
        ),
        "deployed-sha",
        "7"
    )
    .is_err());
}

#[test]
fn import_rejects_every_failed_acceptance_gate_and_corrupt_estimates() {
    let mutations: Vec<fn(&mut CalibrationFile)> = vec![
        |f| f.acceptance.held_out_cells[0].observed = 0.1,
        |f| f.acceptance.held_out_cells.clear(),
        |f| f.acceptance.held_out_log_loss = 0.8,
        |f| f.fit.estimates[0].latent = 1500.001,
        |f| f.acceptance.probe.games = 399,
        |f| f.acceptance.probe.final_display = 3000.0,
        |f| f.acceptance.synthetic_recovery[1].truth = 3000.0,
        |f| f.acceptance.golden_sha256 = "b".repeat(64),
        |f| f.acceptance.seed_spreads[1].estimates[0] += 26.0,
        |f| f.seeds[0] = f.held_out_seed,
        |f| f.fit.estimates[1].standard_error = f64::NAN,
        |f| f.fit.estimates[1].interval_95 = [0.0, 1.0],
        |f| f.excluded_strategies.push("strong".into()),
        |f| f.win_rates[0].wins = 9.0,
        |f| f.win_rates[2].wins = 10.0,
    ];
    for mutate in mutations {
        let mut file = valid_file();
        mutate(&mut file);
        assert!(
            validate_import(&file, "deployed-sha", "7").is_err(),
            "{file:?}"
        );
    }
}

#[test]
fn malformed_fits_fail_and_sparse_heldout_cells_are_reported_not_rejected() {
    let s = spec(Model::Glicko2);
    assert!(fit(&s, &[]).is_err());
    assert!(fit(
        &s,
        &[Observation {
            terms: vec![],
            score: 1.0,
            weight: 1.0
        }]
    )
    .is_err());
    assert!(fit(&s, &[duel(0, 10, 1.0)]).is_err());
    assert!(fit(&s, &[duel(0, 1, f64::NAN)]).is_err());
    assert!(HeldOutCell {
        id: "sparse".into(),
        games: 10,
        observed: 0.1,
        predicted: 0.9
    }
    .passes());
    assert!(!HeldOutCell {
        id: "dense".into(),
        games: 200,
        observed: 0.1,
        predicted: 0.9
    }
    .passes());
}

#[test]
fn the_calibration_file_from_rage_is_accepted() {
    let file: CalibrationFile = serde_json::from_str(include_str!(
        "../../../server/tests/fixtures/rage/calibration.json"
    ))
    .unwrap();
    assert_eq!(file.pool, "rage:ffa");
    validate_import(&file, "rage-server/0.1.0", "1").unwrap();
    assert!(validate_import(&file, "rage-server/0.1.0", "2").is_err());
}
