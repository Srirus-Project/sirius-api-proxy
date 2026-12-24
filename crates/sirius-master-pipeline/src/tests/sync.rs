//! Synchronization from a Master owner that never answers.

use super::support::hub;
use crate::{
    fixtures::sync_policy,
    sync::{Error, Settings, Syncer},
};
use sirius_master::{
    fixtures::{registry_fixture, registry_scope},
    store::WriterLock,
};
use sirius_testkit::{env::TempEnv, http::peer_http_server};

#[tokio::test]
async fn master_sync_whole_deadline_bounds_stalled_owner_and_preserves_current() {
    let (_root, _input, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let (origin, server) = peer_http_server(axum::Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        axum::Json(serde_json::json!({}))
    }))
    .await;
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    let mut policy = sync_policy(origin, token);
    policy.timeout_seconds = 1;
    policy.request_timeout_ms = 5000;
    let settings = Settings {
        token: policy.token().unwrap(),
        policy,
        scope: registry_scope(),
        directory: output.clone(),
        retention: None,
    };
    let syncer = Syncer::new(settings, Some(hub())).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(syncer.update_once().await, Err(Error::Timeout)));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    assert!(WriterLock::acquire(&output).is_ok());
    server.abort();
}
