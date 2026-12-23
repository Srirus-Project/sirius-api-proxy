//! The shared health document.

use crate::api;
use std::time::Duration;

#[test]
fn health_uptime_counts_from_first_mark_and_never_decreases() {
    api::mark_started();
    let started = api::started_at();
    api::mark_started();
    assert_eq!(api::started_at(), started);
    let t = std::time::Instant::now();
    assert_eq!(api::uptime_secs_between(t, t + Duration::from_secs(90)), 90);
    assert_eq!(
        api::uptime_secs_between(t, t + Duration::from_millis(1999)),
        1
    );
    assert_eq!(api::uptime_secs_between(t + Duration::from_secs(5), t), 0);
    let first = api::health_body("x").0["uptime_secs"].as_u64().unwrap();
    let second = api::health_body("x").0["uptime_secs"].as_u64().unwrap();
    assert!(second >= first);
}
