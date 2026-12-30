//! In 5v5 play the CinC owns the side's supply order. Other roles must not
//! replace it with their own slice of the order, and the CinC's list must feed
//! the whole side.

use async_trait::async_trait;
use cna_engine::{default_scenario, Action, ActionError, Event, GameState, Hex, Observation, Role, SupplyShortageReason};
use cna_models::mock::MockAgent;
use cna_models::{run_streaming, run_streaming_team, Agent, ModelError};
use std::sync::Arc;

fn mock_team() -> [Arc<dyn Agent>; 5] {
    std::array::from_fn(|i| Arc::new(MockAgent::new(format!("mock-{i}"))) as Arc<dyn Agent>)
}

#[tokio::test]
async fn team_roles_do_not_overwrite_the_cinc_supply_order() {
    let mut scenario = default_scenario();
    scenario.turn_horizon = 3;
    let state = GameState::new(scenario, 7);
    let result = run_streaming_team(state, mock_team(), mock_team(), |_ev, _st| {}, |_d| {}).await;

    let supply_orders: Vec<Option<Role>> = result
        .decisions
        .iter()
        .flat_map(|decision| {
            decision
                .accepted
                .iter()
                .filter(|action| matches!(action, Action::SupplyOrder { .. }))
                .map(move |_| decision.role)
        })
        .collect();
    assert!(
        !supply_orders.is_empty(),
        "the CinC should issue a supply order"
    );
    assert!(
        supply_orders
            .iter()
            .all(|role| *role == Some(Role::CinC)),
        "only the CinC may set a supply order: {supply_orders:?}"
    );
    let truck_orders: Vec<Option<Role>> = result
        .decisions
        .iter()
        .flat_map(|decision| {
            decision
                .accepted
                .iter()
                .filter(|action| matches!(action, Action::TruckOrder { .. }))
                .map(move |_| decision.role)
        })
        .collect();
    assert!(
        !truck_orders.is_empty(),
        "the CinC should issue a truck order"
    );
    assert!(
        truck_orders.iter().all(|role| *role == Some(Role::CinC)),
        "only the CinC may set a truck order: {truck_orders:?}"
    );

    let refused_orders = result
        .decisions
        .iter()
        .flat_map(|decision| decision.rejected.iter())
        .filter(|rejected| rejected.code.as_deref() == Some("NotControlled"))
        .count();
    assert_eq!(
        refused_orders, 0,
        "other roles should leave the supply order alone"
    );

    let moves = result
        .decisions
        .iter()
        .flat_map(|decision| decision.accepted.iter())
        .filter(|action| matches!(action, Action::Move { .. }))
        .count();
    assert!(
        moves > supply_orders.len(),
        "supply orders must not crowd out the team's moves ({moves} moves, {} supply orders)",
        supply_orders.len()
    );

    let no_order: Vec<_> = result
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Supply {
                side,
                name,
                reason: Some(SupplyShortageReason::NoOrder),
                ..
            } => Some((*side, name.clone())),
            _ => None,
        })
        .collect();
    assert!(
        no_order.is_empty(),
        "the CinC lists every live unit, so nobody should go short for lack of an order: {no_order:?}"
    );
}

#[tokio::test]
async fn mock_does_not_repeat_truck_orders_after_units_move() {
    let mut scenario = default_scenario();
    scenario.turn_horizon = 8;
    let state = GameState::new(scenario, 7);
    let result = run_streaming(
        state,
        Arc::new(MockAgent::new("mock-allied".to_string())),
        Arc::new(MockAgent::new("mock-axis".to_string())),
        |_ev, _st| {},
        |_d| {},
    )
    .await;
    let truck_orders = result
        .decisions
        .iter()
        .flat_map(|decision| decision.accepted.iter())
        .filter(|action| matches!(action, Action::TruckOrder { .. }))
        .count();
    assert!(truck_orders > 0, "the mock should still issue a truck order");
    assert!(
        truck_orders <= 20,
        "the mock should not reissue truck orders whenever units move ({truck_orders} in 8 turns)"
    );
}

struct Fixed {
    name: String,
    plan: Vec<Action>,
}

#[async_trait]
impl Agent for Fixed {
    fn name(&self) -> &str {
        &self.name
    }

    async fn act(
        &self,
        _obs: &Observation,
        _feedback: Option<&ActionError>,
    ) -> Result<Vec<Action>, ModelError> {
        Ok(self.plan.clone())
    }

    async fn chat(&self, _system: &str, _user: &str) -> Result<String, ModelError> {
        Ok(String::new())
    }
}

fn fixed(name: &str, plan: Vec<Action>) -> Arc<dyn Agent> {
    Arc::new(Fixed {
        name: name.to_string(),
        plan,
    })
}

#[tokio::test]
async fn non_cinc_roles_are_refused_the_supply_order() {
    let mut scenario = default_scenario();
    scenario.turn_horizon = 1;
    let state = GameState::new(scenario, 3);
    let allied = [
        fixed("cinc", vec![Action::Pass]),
        fixed(
            "logistics",
            vec![
                Action::SupplyOrder { units: vec![] },
                Action::TruckOrder { assignments: vec![] },
                Action::StockDump {
                    from: Hex { q: 0, r: 0 },
                    to: Hex { q: 1, r: 1 },
                    points: 1,
                    resource: Default::default(),
                },
                Action::EndTurn,
            ],
        ),
        fixed("air", vec![Action::Pass]),
        fixed("front", vec![Action::Pass]),
        fixed("rear", vec![Action::Pass]),
    ];
    let axis: [Arc<dyn Agent>; 5] = std::array::from_fn(|_| fixed("axis", vec![Action::EndTurn]));
    let result = run_streaming_team(state, allied, axis, |_ev, _st| {}, |_d| {}).await;
    let refused: Vec<_> = result
        .decisions
        .iter()
        .filter(|decision| decision.role == Some(Role::Logistics))
        .flat_map(|decision| decision.rejected.iter())
        .filter(|rejected| rejected.code.as_deref() == Some("NotControlled"))
        .collect();
    assert!(
        refused.iter().any(|rejected| rejected.error.contains("supply order")),
        "Logistics supplyOrder should be refused: {refused:?}"
    );
    assert!(
        refused.iter().any(|rejected| rejected.error.contains("truck order")),
        "Logistics truckOrder should be refused: {refused:?}"
    );
    assert!(
        refused.iter().any(|rejected| rejected.error.contains("stock a dump")),
        "Logistics stockDump should be refused: {refused:?}"
    );
    assert!(
        refused.iter().all(|rejected| rejected.error.contains("CinC")),
        "refusals should name the CinC: {refused:?}"
    );
    assert!(
        !result
            .events
            .iter()
            .any(|event| matches!(event, Event::SupplyOrder { .. } | Event::TruckOrder { .. })),
        "a refused order must not change the standing order"
    );
}
