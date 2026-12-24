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

#[tokio::test(start_paused = true)]
async fn a_cooldown_ends_with_a_single_probe_whose_loss_admits_the_next_one() {
    let breaker = Breaker::new(1, COOLDOWN);
    let early = breaker.admit().unwrap();
    assert_eq!(
        breaker.admit().unwrap().finish(true),
        Transition::CooldownStarted
    );
    assert_eq!(breaker.status().cooldown_remaining, COOLDOWN);
    // A call from before the cooldown is no probe: its failure is not reported again.
    assert_eq!(early.finish(true), Transition::None);

    advance(COOLDOWN - Duration::from_millis(1)).await;
    assert!(breaker.admit().is_none());
    advance(Duration::from_millis(1)).await;
    let probe = breaker.admit().unwrap();
    assert!(breaker.status().probing && breaker.admit().is_none());
    drop(probe);
    assert!(!breaker.status().probing);
    assert_eq!(
        breaker.admit().unwrap().finish(true),
        Transition::ProbeFailed
    );
    assert_eq!(breaker.status().cooldown_remaining, COOLDOWN);
    assert!(breaker.admit().is_none());
}

#[tokio::test(start_paused = true)]
async fn only_failures_in_a_row_start_a_cooldown() {
    let breaker = Breaker::new(2, COOLDOWN);
    for _ in 0..3 {
        assert_eq!(breaker.admit().unwrap().finish(true), Transition::None);
        assert_eq!(breaker.status().failures, 1);
        assert_eq!(breaker.admit().unwrap().finish(false), Transition::None);
        assert_eq!(breaker.status().failures, 0);
    }
    // A call without a result says nothing about the node.
    drop(breaker.admit().unwrap());
    assert_eq!(breaker.status().failures, 0);
}
