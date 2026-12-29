//! Supply and water have to reach the units on week 1, or nothing else matters:
//! a starved unit runs dry, and a dry vehicle cannot move at all. The opening
//! week deploys with full stocks; later weeks depend on the side's supply order.

use cna_engine::action::Action;
use cna_engine::fog::Observation;
use cna_engine::unit::SupplyStatus;
use cna_engine::scenario::compass_scenario;
use cna_engine::side::Side;
use cna_engine::state::GameState;
use cna_engine::{ActionErrorKind, SupplyShortageReason, TruckAssignment};

fn supply_counts(obs: &Observation) -> (usize, usize) {
    let mut fed = 0;
    let mut all = 0;
    for u in &obs.units {
        all += 1;
        if u.supply == SupplyStatus::InSupply {
            fed += 1;
        }
    }
    (fed, all)
}

#[test]
fn the_opening_week_deploys_all_units_in_supply() {
    let state = GameState::new(compass_scenario(), 3);
    for side in [Side::Axis, Side::Allied] {
        let (fed, all) = supply_counts(&state.observation(side));
        assert_eq!(fed, all, "{side:?} deployed {fed} of {all} units in supply");
    }
}

#[test]
fn supply_order_is_standing_and_the_observation_forecasts_shortages() {
    let mut state = GameState::new(compass_scenario(), 3);
    state.active = Side::Allied;
    let obs = state.observation(Side::Allied);
    assert!(obs.supply.orders.is_empty(), "no order at the start");
    assert!(
        obs.supply
            .shortages_next_week
            .iter()
            .any(|s| s.reason == SupplyShortageReason::NoOrder),
        "without an order, week 2's shortages must be forecast"
    );

    let mut ids: Vec<u16> = state
        .units
        .values()
        .filter(|u| u.side == Side::Allied && !u.eliminated())
        .map(|u| u.id)
        .collect();
    ids.sort_unstable();
    state
        .apply(Side::Allied, &Action::SupplyOrder { units: ids.clone() })
        .unwrap();
    let obs = state.observation(Side::Allied);
    assert_eq!(obs.supply.orders, ids, "the order is echoed until replaced");
    assert!(
        obs.supply
            .shortages_next_week
            .iter()
            .all(|s| s.reason != SupplyShortageReason::NoOrder),
        "listing the units removes the no-order forecast"
    );
}

#[test]
fn supply_order_rejects_an_enemy_unit() {
    let mut state = GameState::new(compass_scenario(), 3);
    state.active = Side::Allied;
    let enemy = state
        .units
        .values()
        .find(|u| u.side == Side::Axis)
        .unwrap()
        .id;
    assert!(state
        .apply(Side::Allied, &Action::SupplyOrder { units: vec![enemy] })
        .is_err());
}

#[test]
fn dry_infantry_may_still_move_but_a_dry_vehicle_may_not() {
    // §52.4-5: waterless vehicles cannot move; waterless infantry can (it loses
    // the assault and defends at half strength instead).
    let mut state = GameState::new(compass_scenario(), 3);
    state.active = Side::Axis;

    let obs = state.observation(Side::Axis);
    let entry = obs
        .moves
        .iter()
        .find(|m| !m.options.is_empty())
        .expect("at least one Axis unit should have somewhere to go");
    let unit = entry.unit;

    for u in state.units.values_mut() {
        u.water = 0;
    }

    let mut probe = GameState::new(compass_scenario(), 3);
    probe.active = Side::Axis;
    for u in probe.units.values_mut() {
        u.water = 0;
    }
    let opt = entry.options[0].clone();
    let act = Action::Move {
        unit,
        path: opt.path.clone(),
    };
    let mobile = probe.units[&unit].kind.is_mobile();
    let result = probe.apply(Side::Axis, &act);
    if mobile {
        assert!(result.is_err(), "a waterless vehicle moved");
    } else {
        assert!(
            result.is_ok(),
            "a waterless infantry unit was refused: {result:?}"
        );
    }
}

#[test]
fn a_supply_order_lasts_across_weeks_without_being_resent() {
    let mut state = GameState::new(compass_scenario(), 3);
    let side = Side::Allied;
    let mut ids: Vec<u16> = state
        .units
        .values()
        .filter(|u| u.side == side && !u.eliminated())
        .map(|u| u.id)
        .collect();
    ids.sort_unstable();
    if state.active != side {
        let active = state.active;
        state.apply(active, &Action::EndTurn).unwrap();
    }
    assert_eq!(state.active, side);
    state
        .apply(side, &Action::SupplyOrder { units: ids.clone() })
        .unwrap();
    while state.turn == 1 {
        let active = state.active;
        state.apply(active, &Action::EndTurn).unwrap();
    }
    let obs = state.observation(side);
    assert_eq!(obs.supply.orders, ids, "the standing order survived the week");
    assert!(
        obs.supply
            .shortages_this_week
            .iter()
            .all(|s| s.reason != SupplyShortageReason::NoOrder),
        "ordered units are not reported as having no order"
    );
}

#[test]
fn supply_order_errors_name_the_offending_unit() {
    let mut state = GameState::new(compass_scenario(), 3);
    state.active = Side::Allied;
    let enemy = state
        .units
        .values()
        .find(|u| u.side == Side::Axis)
        .unwrap()
        .id;
    let error = state
        .apply(
            Side::Allied,
            &Action::SupplyOrder {
                units: vec![enemy],
            },
        )
        .unwrap_err();
    assert_eq!(error.code, ActionErrorKind::NotYourUnit);
    assert!(
        error.message.contains(&enemy.to_string()),
        "enemy error should name unit {enemy}: {}",
        error.message
    );
    let error = state
        .apply(Side::Allied, &Action::SupplyOrder { units: vec![9999] })
        .unwrap_err();
    assert_eq!(error.code, ActionErrorKind::UnknownUnit);
    assert!(
        error.message.contains("9999"),
        "unknown-unit error should name the id: {}",
        error.message
    );
}

#[test]
fn a_supply_order_drops_eliminated_own_units() {
    let mut state = GameState::new(compass_scenario(), 3);
    state.active = Side::Allied;
    let mut own: Vec<u16> = state
        .units
        .values()
        .filter(|u| u.side == Side::Allied && !u.eliminated())
        .map(|u| u.id)
        .collect();
    own.sort_unstable();
    let dead = own[0];
    let live = own[1];
    state.units.get_mut(&dead).unwrap().hex = None;
    state
        .apply(
            Side::Allied,
            &Action::SupplyOrder {
                units: vec![dead, live],
            },
        )
        .expect("a dead own unit is dropped, not a refusal");
    assert_eq!(state.observation(Side::Allied).supply.orders, vec![live]);
}

#[test]
fn truck_order_is_standing_and_checked_against_the_pool() {
    let mut state = GameState::new(compass_scenario(), 3);
    let side = Side::Allied;
    state.active = side;
    let own = state
        .units
        .values()
        .filter(|u| u.side == side && !u.eliminated())
        .map(|u| u.id)
        .min()
        .unwrap();
    let enemy = state
        .units
        .values()
        .find(|u| u.side == Side::Axis)
        .unwrap()
        .id;
    state
        .apply(
            side,
            &Action::TruckOrder {
                assignments: vec![TruckAssignment {
                    unit: Some(own),
                    route: None,
                    points: 1,
                }],
            },
        )
        .expect("an own formation assignment is legal");
    let obs = state.observation(side);
    assert_eq!(obs.supply.truck_assignments.len(), 1);
    assert_eq!(obs.supply.truck_assignments[0].unit, Some(own));
    assert_eq!(obs.supply.truck_assignments[0].points, 1);
    assert_eq!(obs.supply.trucks_assigned, 1);

    let error = state
        .apply(
            side,
            &Action::TruckOrder {
                assignments: vec![TruckAssignment {
                    unit: Some(enemy),
                    route: None,
                    points: 1,
                }],
            },
        )
        .unwrap_err();
    assert_eq!(error.code, ActionErrorKind::NotYourUnit);

    let error = state
        .apply(
            side,
            &Action::TruckOrder {
                assignments: vec![TruckAssignment {
                    unit: Some(own),
                    route: None,
                    points: obs.supply.trucks_weekly + 1,
                }],
            },
        )
        .unwrap_err();
    assert_eq!(error.code, ActionErrorKind::InvalidAssignment);

    while state.turn == 1 {
        let active = state.active;
        state.apply(active, &Action::EndTurn).unwrap();
    }
    let obs = state.observation(side);
    assert_eq!(
        obs.supply.truck_assignments.len(),
        1,
        "the standing truck order survived the week"
    );
    assert_eq!(obs.supply.truck_assignments[0].unit, Some(own));
}
