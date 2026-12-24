//! The process-wide table gate.

use crate::admission::Gate;

/// Every region and service of a process takes its tables from the same permits. No other test of
/// this binary may use the process-wide gate.
#[tokio::test]
async fn every_handle_of_the_table_gate_shares_one_budget() {
    let mut held = Vec::new();
    for _ in 0..16 {
        held.push(Gate::tables().admit().await.unwrap());
    }
    assert_eq!(Gate::tables().available(), 0);
    let kept = held[0].clone();
    drop(held);
    assert_eq!(Gate::tables().available(), 15);
    drop(kept);
    assert_eq!(Gate::tables().available(), 16);
}
