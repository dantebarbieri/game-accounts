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
        open_eligibility(Pool::Skyjo, Source::RatedVsBots, true, &players)
            .unwrap()
            .eligible
    );
    players[1].account_id = players[0].account_id.clone();
    assert!(open_eligibility(Pool::Skyjo, Source::RatedVsBots, true, &players).is_err());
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

    assert!(
        open_eligibility(Pool::Skyjo, Source::RatedVsBots, true, &bot_seats)
            .unwrap()
            .eligible
    );
    assert!(
        !open_eligibility(Pool::Skyjo, Source::Queue, true, &bot_seats)
            .unwrap()
            .eligible
    );
    assert!(
        open_eligibility(Pool::Pandemic, Source::Room, true, &bot_seats)
            .unwrap()
            .eligible
    );
    bot_seats[1].kind = AccountKind::Full;
    assert!(
        !open_eligibility(Pool::Skyjo, Source::RatedVsBots, true, &bot_seats)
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
        previous_bot_games_today: 0,
        vs_bots: false,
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
    ctx.vs_bots = true;
    ctx.previous_bot_games_today = 10;
    assert_eq!(
        final_eligibility(&open, ctx).reasons,
        [IneligibleReason::BotCap]
    );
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
