use game_ratings::results::*;
use serde_json::json;

#[test]
fn repeated_bot_strategy_accounts_can_fill_several_seats_but_humans_cannot() {
    let mut players = seats(4);
    for seat in &mut players[1..] {
        seat.account_id = "same-bot-strategy".into();
        seat.kind = AccountKind::Bot;
    }
    assert!(
        !open_eligibility(Pool::Skyjo, Source::Room, true, &players)
            .unwrap()
            .eligible
    );
    players[1].account_id = players[0].account_id.clone();
    assert!(open_eligibility(Pool::Skyjo, Source::Room, true, &players).is_err());
}

fn seats(n: u16) -> Vec<FrozenSeat> {
    (0..n)
        .map(|seat| FrozenSeat {
            seat,
            account_id: seat.to_string(),
            kind: AccountKind::Full,
        })
        .collect()
}

#[test]
fn sorry_locked_places_survive_abandon_exact_schedule() {
    let outcomes = [
        SeatOutcome {
            seat: 0,
            outcome: SeatOutcomeKind::Finished { place: 1 },
            at: 1,
        },
        SeatOutcome {
            seat: 1,
            outcome: SeatOutcomeKind::Finished { place: 2 },
            at: 2,
        },
        SeatOutcome {
            seat: 2,
            outcome: SeatOutcomeKind::Disconnect,
            at: 3,
        },
    ];
    let result = synthesize_abandon(Pool::SorryPlayOut, &seats(4), &outcomes)
        .unwrap()
        .unwrap();
    assert_eq!(
        result.iter().map(|p| p.place).collect::<Vec<_>>(),
        [1, 2, 4, 3]
    );
    let mut bad = result;
    bad.swap(0, 2);
    bad[0].place = 1;
    assert!(validate_placements(Pool::SorryPlayOut, &seats(4), &outcomes, &bad, false).is_err());
}

#[test]
fn skyjo_unresolved_players_tie_above_forfeiter_and_all_leave_order() {
    let outcomes = [SeatOutcome {
        seat: 0,
        outcome: SeatOutcomeKind::Resign,
        at: 1,
    }];
    let result = synthesize_abandon(Pool::Skyjo, &seats(4), &outcomes)
        .unwrap()
        .unwrap();
    assert_eq!(
        result.iter().map(|p| p.place).collect::<Vec<_>>(),
        [4, 1, 1, 1]
    );
    let outcomes: Vec<_> = (0..4)
        .map(|seat| SeatOutcome {
            seat,
            outcome: SeatOutcomeKind::Disconnect,
            at: i64::from(seat),
        })
        .collect();
    let result = synthesize_abandon(Pool::Skyjo, &seats(4), &outcomes)
        .unwrap()
        .unwrap();
    assert_eq!(
        result.iter().map(|p| p.place).collect::<Vec<_>>(),
        [4, 3, 2, 1]
    );
    assert!(synthesize_abandon(Pool::Skyjo, &seats(4), &[])
        .unwrap()
        .is_none());
}

#[test]
fn simultaneous_forfeits_tie_and_structural_failures_are_rejected() {
    let outcomes: Vec<_> = (0..2)
        .map(|seat| SeatOutcome {
            seat,
            outcome: SeatOutcomeKind::Timeout,
            at: 1,
        })
        .collect();
    assert_eq!(
        synthesize_abandon(Pool::Stratego, &seats(2), &outcomes)
            .unwrap()
            .unwrap(),
        [
            Placement { seat: 0, place: 1 },
            Placement { seat: 1, place: 1 }
        ]
    );
    assert!(validate_placements(
        Pool::Stratego,
        &seats(2),
        &[],
        &[
            Placement { seat: 0, place: 1 },
            Placement { seat: 0, place: 2 }
        ],
        false
    )
    .is_err());
    assert!(validate_placements(
        Pool::Stratego,
        &seats(2),
        &[],
        &[
            Placement { seat: 0, place: 2 },
            Placement { seat: 1, place: 3 }
        ],
        false
    )
    .is_err());
}

#[test]
fn source_full_account_and_bot_rules_are_frozen_at_open() {
    assert!(
        open_eligibility(Pool::Stratego, Source::Queue, true, &seats(2))
            .unwrap()
            .eligible
    );
    assert!(
        !open_eligibility(Pool::Stratego, Source::Room, true, &seats(2))
            .unwrap()
            .eligible
    );
    assert!(
        open_eligibility(Pool::StrategoCorrespondence, Source::Seek, true, &seats(2))
            .unwrap()
            .eligible
    );
    assert!(
        !open_eligibility(
            Pool::StrategoCorrespondence,
            Source::Challenge,
            true,
            &seats(2)
        )
        .unwrap()
        .eligible
    );
    let mut bot_seats = seats(4);
    for seat in &mut bot_seats[1..] {
        seat.kind = AccountKind::Bot;
    }

    for (pool, count) in [
        (Pool::Stratego, 2),
        (Pool::FieldTactics, 2),
        (Pool::StrategoCorrespondence, 2),
        (Pool::FieldTacticsCorrespondence, 2),
        (Pool::Skyjo, 4),
        (Pool::FiveCrowns, 4),
        (Pool::FiveCrownsJanet, 4),
        (Pool::Flip7, 4),
        (Pool::Rage, 4),
        (Pool::SorryPlayOut, 4),
        (Pool::Pandemic, 4),
    ] {
        for source in [Source::Room, Source::Queue, Source::Seek] {
            let result = open_eligibility(pool, source, true, &bot_seats[..count]).unwrap();
            assert!(!result.eligible);
            assert!(result.reasons.contains(&IneligibleReason::BotPresent));
        }
    }
    assert!(
        open_eligibility(Pool::Pandemic, Source::Room, true, &seats(4))
            .unwrap()
            .eligible
    );
    bot_seats[0].kind = AccountKind::Guest;
    assert!(
        open_eligibility(Pool::Pandemic, Source::Room, true, &bot_seats)
            .unwrap()
            .reasons
            .contains(&IneligibleReason::HumanNotFull)
    );
}

#[test]
fn short_forfeits_still_rate_but_caps_always_apply() {
    let open = Eligibility {
        eligible: true,
        reasons: vec![],
    };
    let mut ctx = FinalizationContext {
        previous_pair_games_today: 0,
        has_human_opponents: true,
        has_forfeit: false,
        duration_secs: 1,
        moves: 0,
        minimum_duration_secs: 60,
        minimum_moves: 5,
    };
    assert_eq!(
        final_eligibility(&open, ctx).reasons,
        [IneligibleReason::TooShort]
    );
    ctx.has_forfeit = true;
    assert!(final_eligibility(&open, ctx).eligible);
    ctx.previous_pair_games_today = 3;
    assert_eq!(
        final_eligibility(&open, ctx).reasons,
        [IneligibleReason::PairCap]
    );
    ctx.has_human_opponents = false;
    assert!(final_eligibility(&open, ctx).eligible);
}

#[test]
fn canonical_hash_sorts_nested_keys_but_preserves_array_order() {
    let a: serde_json::Value = serde_json::from_str(r#"{"z":[{"b":2,"a":1}],"a":true}"#).unwrap();
    let b = json!({"a":true,"z":[{"a":1,"b":2}]});
    assert_eq!(canonical_hash(&a).unwrap(), canonical_hash(&b).unwrap());
    assert_eq!(
        String::from_utf8(canonical_json(&a).unwrap()).unwrap(),
        r#"{"a":true,"z":[{"a":1,"b":2}]}"#
    );
    assert_ne!(
        canonical_hash(&json!([1, 2])).unwrap(),
        canonical_hash(&json!([2, 1])).unwrap()
    );
}

#[test]
fn card_game_seat_counts_match_their_tables() {
    for (pool, most) in [
        (Pool::Skyjo, 8),
        (Pool::Flip7, 8),
        (Pool::Rage, 8),
        (Pool::FiveCrowns, 7),
        (Pool::FiveCrownsJanet, 7),
    ] {
        assert!(!pool.seat_count_valid(1));
        assert!(pool.seat_count_valid(2));
        assert!(pool.seat_count_valid(most));
        assert!(!pool.seat_count_valid(most + 1));
    }
}
