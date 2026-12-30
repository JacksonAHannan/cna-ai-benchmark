//! The plan parser meets models that have not read the schema closely. A
//! refusal from the engine is a rules problem worth measuring; a plan the parser
//! could not read is a schema problem, and those two must not be confused.

use cna_engine::Action;
use cna_models::parse_plan;

#[test]
fn the_documented_shape_still_parses() {
    let plan = parse_plan(r#"[{"type":"move","unit":3,"path":[{"q":1,"r":2},{"q":2,"r":2}]},{"type":"endTurn"}]"#)
        .expect("canonical plan");
    assert_eq!(plan.len(), 2);
    assert!(matches!(&plan[0], Action::Move { unit, path } if *unit == 3 && path.len() == 2));
    assert!(matches!(plan[1], Action::EndTurn));
}

#[test]
fn action_names_type_and_to_names_a_one_step_path() {
    let plan = parse_plan(r#"[{"action":"move","unit":7,"to":{"q":4,"r":5}},{"action":"end_turn"}]"#)
        .expect("alias plan");
    match &plan[0] {
        Action::Move { unit, path } => {
            assert_eq!(*unit, 7u16 as cna_engine::UnitId);
            assert_eq!(path.len(), 1, "a bare destination is a one-step path");
            assert_eq!((path[0].q, path[0].r), (4, 5));
        }
        other => panic!("expected a move, got {other:?}"),
    }
    assert!(matches!(plan[1], Action::EndTurn));
}

#[test]
fn a_plan_wrapped_in_an_actions_key_is_unwrapped() {
    let plan = parse_plan(r#"{"actions":[{"type":"move","unit":1,"path":[{"q":0,"r":0}]},{"type":"endTurn"}]}"#)
        .expect("wrapped plan");
    assert_eq!(plan.len(), 2);
}

#[test]
fn hexes_may_be_written_as_text_or_pairs() {
    let plan = parse_plan(
        r#"[{"type":"move","unit":2,"path":["10,4","11,4"]},{"type":"attack","attacker":5,"target":9},{"type":"endTurn"}]"#,
    )
    .expect("text hexes");
    match &plan[0] {
        Action::Move { path, .. } => {
            assert_eq!((path[1].q, path[1].r), (11, 4));
        }
        other => panic!("expected a move, got {other:?}"),
    }
    assert!(matches!(&plan[1], Action::Attack { attacker: 5, target: 9, .. }));
}

#[test]
fn a_victim_is_a_target_and_a_recon_squadron_is_a_unit() {
    let plan = parse_plan(
        r#"[{"type":"attack","attacker":4,"victim":8},{"type":"recon","unit":6,"target":"3,3"},{"type":"endTurn"}]"#,
    )
    .expect("victim and recon aliases");
    assert!(matches!(&plan[0], Action::Attack { attacker: 4, target: 8, .. }));
    match &plan[1] {
        Action::AirRecon { squadron, target } => {
            assert_eq!(*squadron, 6);
            assert_eq!((target.q, target.r), (3, 3));
        }
        other => panic!("expected a recon, got {other:?}"),
    }
}

#[test]
fn prose_around_the_array_is_still_tolerated() {
    let plan = parse_plan(
        "Here is my plan for the week:\n```json\n[{\"type\":\"pass\"},{\"type\":\"endTurn\"}]\n```\nGood luck.",
    )
    .expect("fenced plan");
    assert_eq!(plan.len(), 2);
}

#[test]
fn brackets_in_prose_do_not_hide_the_plan() {
    let plan = parse_plan(
        "5th Light [the fast one] will push east, {probably}:\n[{\"type\":\"pass\"},{\"type\":\"endTurn\"}]\nThat is all.",
    )
    .expect("plan after bracketed prose");
    assert_eq!(plan.len(), 2);
}

#[test]
fn a_prose_wrapper_drops_the_commentary() {
    let plan = parse_plan(
        "{\"commentary\":\"Hold the port.\",\"actions\":[{\"type\":\"pass\"},{\"type\":\"endTurn\"}]}",
    )
    .expect("wrapped plan with commentary");
    assert_eq!(plan.len(), 2);
}

#[test]
fn a_truncated_or_broken_plan_is_an_error() {
    assert!(parse_plan(r#"[{"type":"move","unit":1,"to":{"q":0,"r":0}},{"type":"attack","attacker":2},{"type":"mo"#).is_err());
    assert!(parse_plan(r#"[{"type":"pass"},{"type":"endTurn"},]"#).is_err());
    assert!(parse_plan("[{\"type\":\"pass\"}, // hold\n{\"type\":\"endTurn\"}]").is_err());
}

#[test]
fn an_example_action_in_prose_does_not_replace_the_plan_array() {
    let plan = parse_plan(
        "Ending with {\"type\":\"endTurn\"} as required:\n[{\"type\":\"pass\"},{\"type\":\"endTurn\"}]",
    )
    .expect("array after an example object");
    assert!(matches!(plan[..], [Action::Pass, Action::EndTurn]));

    let plan = parse_plan(
        "I will not just {\"type\":\"pass\"} this week.\n[{\"type\":\"move\",\"unit\":1,\"to\":{\"q\":0,\"r\":0}},{\"type\":\"endTurn\"}]",
    )
    .expect("array after a negated example");
    assert!(matches!(plan[0], Action::Move { .. }));
    assert!(matches!(plan[1], Action::EndTurn));
}

#[test]
fn the_last_plan_array_in_prose_wins() {
    let plan = parse_plan("Draft: [{\"type\":\"pass\"}]\nFinal: [{\"type\":\"endTurn\"}]").expect("final plan");
    assert!(matches!(plan[..], [Action::EndTurn]));
}

#[test]
fn a_json_example_in_prose_does_not_hide_the_plan() {
    let plan = parse_plan("The board says {\"turn\": 5}:\n[{\"type\":\"pass\"}]").expect("plan after quoted json");
    assert!(matches!(plan[..], [Action::Pass]));
}

#[test]
fn an_empty_plan_is_an_error_not_an_empty_turn() {
    // The harness asks again rather than recording a turn that never happened.
    assert!(parse_plan("[]").is_err());
    assert!(parse_plan("I cannot help with that.").is_err());
}

#[test]
fn a_plan_is_a_standing_intent_with_a_hex_goal() {
    let plan = parse_plan(
        r#"[{"type":"plan","unit":3,"goal":"33,89","note":"1st Armoured: Sidi Barrani, then hold"}]"#,
    )
    .expect("plan");
    match &plan[0] {
        Action::SetPlan { unit, goal, note } => {
            assert_eq!(*unit, 3);
            assert_eq!(goal.q, 33);
            assert_eq!(goal.r, 89);
            assert_eq!(note.as_deref(), Some("1st Armoured: Sidi Barrani, then hold"));
        }
        other => panic!("expected a plan, got {other:?}"),
    }
    // `to` is accepted for the goal, as it is for a move.
    let plan = parse_plan(r#"[{"type":"plan","unit":3,"to":[33,89]}]"#).expect("plan via to");
    assert!(matches!(&plan[0], Action::SetPlan { goal, .. } if goal.q == 33 && goal.r == 89));
}

#[test]
fn a_supply_order_parses_with_units_or_a_single_unit_alias() {
    let plan = parse_plan(r#"[{"type":"supplyOrder","units":[3,1,2]},{"type":"endTurn"}]"#)
        .expect("supply order");
    assert!(matches!(&plan[0], Action::SupplyOrder { units } if units == &vec![3, 1, 2]));
    let plan = parse_plan(r#"[{"type":"supply_order","unit":7}]"#).expect("supply order alias");
    assert!(matches!(&plan[0], Action::SupplyOrder { units } if units == &vec![7]));
}

#[test]
fn a_truck_order_parses_formations_and_depot_routes() {
    let plan = parse_plan(
        r#"[{"type":"truckOrder","assignments":[{"unit":3,"points":1},{"route":"2,14","points":2}]},{"type":"endTurn"}]"#,
    )
    .expect("truck order");
    match &plan[0] {
        Action::TruckOrder { assignments } => {
            assert_eq!(assignments.len(), 2);
            assert_eq!(assignments[0].unit, Some(3));
            assert_eq!(assignments[0].points, 1);
            assert_eq!(assignments[1].unit, None);
            let route = assignments[1].route.expect("route hex");
            assert_eq!((route.q, route.r), (2, 14));
            assert_eq!(assignments[1].points, 2);
        }
        other => panic!("expected a truck order, got {other:?}"),
    }

    let alias = parse_plan(
        r#"[{"type":"truck_assignments","trucks":[{"unit":7,"points":1},{"depot":[2,14],"points":3}]}]"#,
    )
    .expect("truck alias");
    match &alias[0] {
        Action::TruckOrder { assignments } => {
            assert_eq!(assignments[0].unit, Some(7));
            assert_eq!(assignments[1].route.map(|h| (h.q, h.r)), Some((2, 14)));
            assert_eq!(assignments[1].points, 3);
        }
        other => panic!("expected a truck order, got {other:?}"),
    }

    let loose = parse_plan(
        r#"[{"type":"trucks","assignments":[{"unitId":"3","points":"1"}]},{"type":"truckOrder","unit":4,"points":1},{"type":"truckOrder","route":"2,14","points":1}]"#,
    )
    .expect("loose truck spellings");
    match &loose[0] {
        Action::TruckOrder { assignments } => {
            assert_eq!(assignments[0].unit, Some(3));
            assert_eq!(assignments[0].points, 1);
        }
        other => panic!("expected a truck order, got {other:?}"),
    }
    match &loose[1] {
        Action::TruckOrder { assignments } => {
            assert_eq!(assignments[0].unit, Some(4));
            assert_eq!(assignments[0].points, 1);
        }
        other => panic!("expected a truck order, got {other:?}"),
    }
    match &loose[2] {
        Action::TruckOrder { assignments } => {
            assert_eq!(assignments[0].route.map(|h| (h.q, h.r)), Some((2, 14)));
        }
        other => panic!("expected a truck order, got {other:?}"),
    }
}

#[test]
fn forward_dump_actions_parse_with_loose_hex_and_number_spellings() {
    let plan = parse_plan(
        r#"[{"type":"buildDump","unitId":"4"},{"type":"supply_dump","from":"2,14","to":[8,20],"points":"12"}]"#,
    )
    .expect("dump actions");
    assert!(matches!(&plan[0], Action::BuildDump { unit: 4 }));
    match &plan[1] {
        Action::StockDump {
            from, to, points, ..
        } => {
            assert_eq!((from.q, from.r), (2, 14));
            assert_eq!((to.q, to.r), (8, 20));
            assert_eq!(*points, 12);
        }
        other => panic!("expected a stockDump, got {other:?}"),
    }

    let alias = parse_plan(r#"[{"type":"constructDump","unit":7}]"#).expect("alias");
    assert!(matches!(&alias[0], Action::BuildDump { unit: 7 }));
}

#[test]
fn convoy_orders_parse_with_alias_spellings() {
    for reply in [
        r#"[{"type":"convoyOrder","ammoPercent":10,"fuelPercent":70,"storesPercent":20}]"#,
        r#"[{"type":"convoy","ammo":"10","fuel":"70","stores":20}]"#,
    ] {
        let plan = parse_plan(reply).expect("plan parses");
        assert!(
            matches!(
                plan[0],
                Action::ConvoyOrder { mix } if mix.fuel_percent == 70 && mix.ammo_percent == 10
                    && mix.stores_percent == 20
            ),
            "{plan:?}"
        );
    }
}
