//! The state machine that attributes failures to the network path.

use serde_json::json;
use std::time::Duration;

#[test]
fn path_health_attributes_streaks_and_admits_one_probe_at_a_time() {
    use crate::{
        accounts::Charge,
        path_health::{Outcome, PathHealth, Transition},
    };
    let policy = crate::accounts::PoolPolicy {
        failure_threshold: 2,
        cooldown_seconds: 60,
    };
    let fault = Outcome::Fault("upstream_timeout");
    let path = PathHealth::new(&policy, true);
    assert_eq!(path.interval(), Duration::from_secs(5));
    // Faults seen by one account alone stay that account's.
    for _ in 0..3 {
        let change = path.record(Some("a"), fault);
        assert_eq!(change.transition, Transition::None);
        assert!(change.attributed.is_none());
    }
    assert_eq!(path.charge(), Charge::Account { streak: Some(1) });
    assert_eq!(path.status()["state"], "closed");
    assert!(path.admit().is_some());
    // A second account attributes the streak to the path, which opens at the threshold.
    let change = path.record(Some("b"), fault);
    assert_eq!(change.transition, Transition::Opened);
    assert_eq!(change.attributed, Some(1));
    assert!(path.attributed(1));
    assert_eq!(path.charge(), Charge::Path);
    assert_eq!(path.status()["state"], "open");
    assert!(path.status()["cooldown_remaining_ms"].as_u64().unwrap() > 4000);
    assert!(path.admit().is_none());
    // Exactly one probe once the interval has passed; its failure restarts the interval.
    path.expire_for_test();
    let probe = path.admit().expect("probe");
    assert!(path.admit().is_none());
    assert_eq!(path.status()["state"], "probing");
    assert_eq!(path.record(None, fault).transition, Transition::ProbeFailed);
    drop(probe);
    assert!(path.admit().is_none());
    // A probe dropped without an outcome releases its slot.
    path.expire_for_test();
    drop(path.admit().expect("probe"));
    let probe = path.admit().expect("probe after release");
    assert_eq!(
        path.record(Some("a"), Outcome::Healthy).transition,
        Transition::Recovered
    );
    drop(probe);
    assert_eq!(
        path.status(),
        json!({"state":"closed","failures":0,"attributed":false,"cooldown_remaining_ms":0})
    );
    assert_eq!(path.charge(), Charge::Account { streak: None });
    // The next streak has a new number; an anonymous fault attributes it at once.
    let change = path.record(None, fault);
    assert_eq!(change.transition, Transition::None);
    assert_eq!(change.attributed, Some(2));
    assert!(!path.attributed(1) && path.attributed(2));
    assert_eq!(path.record(Some("a"), fault).transition, Transition::Opened);
    // A fault while open without a probe only extends the interval.
    assert_eq!(path.record(Some("a"), fault).transition, Transition::None);
    // The SDK path attributes every fault, whatever its source.
    let sdk = PathHealth::new(
        &crate::accounts::PoolPolicy {
            failure_threshold: 2,
            cooldown_seconds: 1,
        },
        false,
    );
    assert_eq!(sdk.interval(), Duration::from_secs(1));
    assert_eq!(sdk.record(Some("a"), fault).attributed, Some(1));
    assert_eq!(sdk.record(Some("a"), fault).transition, Transition::Opened);
}
