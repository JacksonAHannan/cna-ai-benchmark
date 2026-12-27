//! A cancelled game stops at once: the call in flight is dropped, no new one
//! starts, and the record says so.

use cna_engine::{Action, ActionError, GameState, Observation};
use cna_models::{run_streaming_with_control, Agent, ModelError, TurnGate};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::watch;

struct Gate(watch::Sender<bool>);

#[async_trait::async_trait]
impl TurnGate for Gate {
    async fn before_plan(&self, _turn: u32, _stage: u8) {}

    async fn cancelled(&self) {
        let _ = self.0.subscribe().wait_for(|cancelled| *cancelled).await;
    }

    fn close(&self) -> bool {
        *self.0.borrow()
    }
}

/// Cancels the game while it is being asked, then never answers.
struct Hangs {
    gate: Arc<Gate>,
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl Agent for Hangs {
    fn name(&self) -> &str {
        "hangs"
    }

    async fn act(&self, _obs: &Observation, _last: Option<&ActionError>) -> Result<Vec<Action>, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.gate.0.send_replace(true);
        std::future::pending().await
    }

    async fn chat(&self, _system: &str, _user: &str) -> Result<String, ModelError> {
        unreachable!("a game never chats")
    }
}

#[tokio::test]
async fn cancelling_drops_the_call_in_flight_and_makes_no_more() {
    let gate = Arc::new(Gate(watch::Sender::new(false)));
    let agent = Arc::new(Hangs { gate: gate.clone(), calls: AtomicUsize::new(0) });
    let state = GameState::new(cna_engine::default_scenario(), 1);

    let run = run_streaming_with_control(
        state,
        agent.clone(),
        agent.clone(),
        &[],
        Some(gate as Arc<dyn TurnGate>),
        |_, _| {},
        |_| {},
    );
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), run)
        .await
        .expect("the hanging call is dropped");

    assert!(result.cancelled);
    assert_eq!(agent.calls.load(Ordering::SeqCst), 1);
    assert!(result.decisions.is_empty());
    assert_eq!(result.stats.winner, None);
}
