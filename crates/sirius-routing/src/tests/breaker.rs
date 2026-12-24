//! The health of one node.

use crate::breaker::{Breaker, Transition};
use std::time::Duration;
use tokio::time::advance;

const COOLDOWN: Duration = Duration::from_secs(30);

/// Every call comes after the cooldown that the one before may have started.
#[tokio::test(start_paused = true)]
async fn node_health_reports_each_transition_once() {
    let breaker = Breaker::new(2, COOLDOWN);
    let mut transitions = Vec::new();
    for failed in [true, true, true, false, true, false] {
        advance(COOLDOWN).await;
        let permit = breaker.admit().expect("admitted");
        transitions.push(permit.finish(failed));
    }
    assert_eq!(
        transitions,
        [
            Transition::None,
            Transition::CooldownStarted,
            Transition::ProbeFailed,
            Transition::Recovered,
            Transition::None,
            Transition::None,
        ]
    );
}
