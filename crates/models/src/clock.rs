//! A turn's thinking budget.
//!
//! Wall-clock time from the start of the turn, minus time spent waiting on a
//! live-gate pause, retry backoff, or a failed connection attempt. A request
//! that connects is charged from the moment it starts, so DNS/TCP/TLS setup,
//! the wait for headers and the stream all count toward the turn.

use parking_lot::Mutex;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long the one forced "send your plan now" call may take.
pub const FORCED_PLAN_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug)]
pub struct TurnClock {
    inner: Arc<Mutex<ClockState>>,
}

#[derive(Debug)]
struct ClockState {
    limit: Option<Duration>,
    started: Instant,
    paused_at: Option<Instant>,
    paused_total: Duration,
    forced_used: bool,
    forced_plan: bool,
}

impl TurnClock {
    pub fn new(limit: Option<Duration>) -> Self {
        TurnClock {
            inner: Arc::new(Mutex::new(ClockState {
                limit,
                started: Instant::now(),
                paused_at: None,
                paused_total: Duration::ZERO,
                forced_used: false,
                forced_plan: false,
            })),
        }
    }

    pub fn is_limited(&self) -> bool {
        self.inner.lock().limit.is_some()
    }

    /// Time left on the turn, or `None` when the game has no limit.
    pub fn remaining(&self) -> Option<Duration> {
        let state = self.inner.lock();
        let limit = state.limit?;
        let mark = state.paused_at.unwrap_or_else(Instant::now);
        let active = mark
            .saturating_duration_since(state.started)
            .saturating_sub(state.paused_total);
        Some(limit.saturating_sub(active))
    }

    pub fn expired(&self) -> bool {
        matches!(self.remaining(), Some(left) if left.is_zero())
    }

    /// Stop the clock while waiting on a live gate, memory recall, or retry backoff.
    pub fn pause(&self) {
        let mut state = self.inner.lock();
        if state.paused_at.is_none() {
            state.paused_at = Some(Instant::now());
        }
    }

    /// Resume the clock and return how long it was paused.
    pub fn resume(&self) -> Duration {
        let mut state = self.inner.lock();
        let Some(at) = state.paused_at.take() else {
            return Duration::ZERO;
        };
        let paused = at.elapsed();
        state.paused_total += paused;
        paused
    }

    /// Count a failed connection attempt as outside the turn's budget.
    pub fn refund(&self, duration: Duration) {
        let mut state = self.inner.lock();
        state.paused_total = state.paused_total.saturating_add(duration);
    }

    /// Claim the turn's one forced follow-up call.
    pub fn take_forced(&self) -> bool {
        let mut state = self.inner.lock();
        if state.forced_used {
            false
        } else {
            state.forced_used = true;
            true
        }
    }

    /// Record that the next plan came from the forced follow-up.
    pub fn mark_forced_plan(&self) {
        self.inner.lock().forced_plan = true;
    }

    /// Consume whether the last plan came from the forced follow-up.
    pub fn take_forced_plan(&self) -> bool {
        std::mem::take(&mut self.inner.lock().forced_plan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_time_does_not_count_against_the_limit() {
        let clock = TurnClock::new(Some(Duration::from_secs(10)));
        clock.pause();
        std::thread::sleep(Duration::from_millis(40));
        let paused = clock.resume();
        assert!(paused >= Duration::from_millis(35));
        let left = clock.remaining().unwrap();
        assert!(left > Duration::from_secs(9), "left {left:?}");
    }

    #[test]
    fn a_refunded_connection_attempt_does_not_spend_the_budget() {
        let clock = TurnClock::new(Some(Duration::from_secs(10)));
        clock.refund(Duration::from_secs(4));
        assert!(clock.remaining().unwrap() > Duration::from_secs(9));
    }

    #[test]
    fn the_forced_call_is_offered_once_per_turn() {
        let clock = TurnClock::new(Some(Duration::from_secs(1)));
        assert!(clock.take_forced());
        assert!(!clock.take_forced());
    }

    #[test]
    fn a_forced_plan_is_reported_once() {
        let clock = TurnClock::new(Some(Duration::from_secs(1)));
        clock.mark_forced_plan();
        assert!(clock.take_forced_plan());
        assert!(!clock.take_forced_plan());
    }

    #[test]
    fn an_unlimited_clock_never_expires() {
        let clock = TurnClock::new(None);
        assert_eq!(clock.remaining(), None);
        assert!(!clock.expired());
    }
}
