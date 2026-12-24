//! The Master data that the client reports from its own VERSION answer.

use crate::{
    error::AppError,
    tests::support::{
        announcements_reply, client, config, fixture, grpc_reply, maintenance_reply, Reply,
    },
};
use serde_json::json;
use sirius_core::rpc::ANNOUNCEMENTS;

#[tokio::test]
async fn announced_master_takes_versions_and_cdn_from_one_answer() {
    let assets = |version: &str| format!(r#"{{"version":"{version}","iOS":"h"}}"#);
    let f = fixture(vec![
        Reply::version()
            .header("x-asset-version", &assets("1.3.1"))
            .header("x-sirius-cred", "fixture-cdn-secret"),
        Reply::version().header("x-sirius-cred", "unconfigured-password"),
        Reply::version()
            .header("x-sirius-env", "https://elsewhere.example")
            .header("x-sirius-cred", "fixture-cdn-secret"),
    ])
    .await;
    let cfg = config();
    let c = client(&f, cfg.clone());
    let announced = c.announced_master().await.unwrap();
    assert_eq!(announced.version, "master-fixture");
    assert_eq!(announced.resource_version.as_deref(), Some("1.3.1"));
    assert_eq!(announced.cdn_root, cfg.default_cdn_root);
    assert_eq!(
        announced.cdn_password.as_deref(),
        Some("fixture-cdn-secret")
    );
    // This answer has no asset version, so there is none, although the client knows one.
    let announced = c.announced_master().await.unwrap();
    assert_eq!(announced.resource_version, None);
    assert_eq!(announced.cdn_password, None);
    // The password belongs to the configured root only.
    let announced = c.announced_master().await.unwrap();
    assert_eq!(announced.cdn_root, "https://elsewhere.example");
    assert_eq!(announced.cdn_password, None);
}

#[tokio::test]
async fn announced_master_tells_maintenance_from_other_failures() {
    let f = fixture(vec![
        maintenance_reply("2"),
        // Said beside an answer that is complete.
        Reply::version().header("x-sirius-error-code", "UNDER_MAINTENANCE"),
        grpc_reply("13"),
        announcements_reply().header("x-sirius-error-code", "UNDER_MAINTENANCE"),
        Reply::version(),
    ])
    .await;
    let c = client(&f, config());
    for _ in 0..2 {
        assert!(matches!(
            c.announced_master().await,
            Err(AppError::Maintenance(_))
        ));
    }
    assert!(matches!(
        c.announced_master().await,
        Err(AppError::Grpc(13))
    ));
    // Maintenance that another answer reported says nothing about the next one.
    c.call(ANNOUNCEMENTS, json!({"selectedTab": 0}))
        .await
        .unwrap();
    assert!(c.observation().await.maintenance);
    assert_eq!(
        c.announced_master().await.unwrap().version,
        "master-fixture"
    );
}
