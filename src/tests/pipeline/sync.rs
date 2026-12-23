//! Synchronization from a Master owner that never answers.

use crate::{
    client::GameClient,
    tests::support::{master_sync_config, peer_http_server, registry_fixture},
};

#[tokio::test]
async fn master_sync_whole_deadline_bounds_stalled_owner_and_preserves_current() {
    let (_root, _input, output, _) = registry_fixture();
    let before = std::fs::read(output.join("CURRENT")).unwrap();
    let (origin, server) = peer_http_server(axum::Router::new().fallback(|| async {
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        axum::Json(serde_json::json!({}))
    }))
    .await;
    let mut cfg = master_sync_config(origin, output.clone());
    cfg.master_sync.as_mut().unwrap().timeout_seconds = 1;
    cfg.master_sync.as_mut().unwrap().request_timeout_ms = 5000;
    let syncer =
        crate::master_sync::Syncer::new(&cfg, GameClient::new(cfg.clone()).unwrap()).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(
        syncer.update_once().await,
        Err(crate::master_sync::Error::Timeout)
    ));
    assert!(start.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), before);
    assert!(crate::master::WriterLock::acquire(&output).is_ok());
    server.abort();
}
