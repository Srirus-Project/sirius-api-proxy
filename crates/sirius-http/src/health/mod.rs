//! The health document of a service: liveness only. What the regions can do is in [`regions`].
pub mod regions;

use axum::{routing::get, Json, Router};
use serde_json::{json, Value};
use std::{sync::OnceLock, time::Instant};

static STARTED: OnceLock<Instant> = OnceLock::new();
fn started() -> Instant {
    *STARTED.get_or_init(Instant::now)
}
/// Records the process start reported as `uptime_secs`; `main()` calls this first. Later calls keep
/// the first instant. Without `main()` (library or test use) the clock starts at the first call of
/// `router()` or `body()`.
pub fn mark_started() {
    started();
}
/// Whole seconds from `start` to `now`, truncated; 0 if `now` is earlier.
fn uptime_secs_between(start: Instant, now: Instant) -> u64 {
    now.saturating_duration_since(start).as_secs()
}
/// The `/health` body that all services share. This crate has no version of its own, so the caller
/// names the service and the version of the program.
pub fn body(service: &str, version: &str) -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": service,
        "version": version,
        "uptime_secs": uptime_secs_between(started(), Instant::now()),
    }))
}
/// `GET /health` with [`body`].
pub fn router(service: &'static str, version: &'static str) -> Router {
    started();
    Router::new().route(
        "/health",
        get(move || async move { body(service, version) }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn health_uptime_counts_from_first_mark_and_never_decreases() {
        mark_started();
        let first_mark = started();
        mark_started();
        assert_eq!(started(), first_mark);
        let t = Instant::now();
        assert_eq!(uptime_secs_between(t, t + Duration::from_secs(90)), 90);
        assert_eq!(uptime_secs_between(t, t + Duration::from_millis(1999)), 1);
        assert_eq!(uptime_secs_between(t + Duration::from_secs(5), t), 0);
        let uptime = || body("x", "1.2.3").0["uptime_secs"].as_u64().unwrap();
        let first = uptime();
        assert!(uptime() >= first);
    }

    #[tokio::test]
    async fn health_names_the_service_and_version_of_the_caller() {
        let app = router("some-service", "1.2.3");
        let (status, mut document) = sirius_testkit::http::get_json(&app, "/health", "").await;
        assert_eq!(status, 200);
        assert!(document["uptime_secs"].take().is_u64());
        assert_eq!(
            document,
            json!({"status":"ok","service":"some-service","version":"1.2.3","uptime_secs":null})
        );
    }
}
