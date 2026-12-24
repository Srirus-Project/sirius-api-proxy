//! Selection of resource versions and catalog hashes.

use crate::{catalog, tests::support::peer_http_server};
use serde_json::json;
use sirius_core::{error::AppError, region::Platform};
use std::time::Duration;

fn select(raw: &str, client: &str) -> Result<(String, String), AppError> {
    catalog::select_platform(raw, client, Platform::Ios)
}

#[test]
fn version_selection_is_numeric_and_rejects_unsafe_or_inapplicable_paths() {
    let raw = r#"{"live":[{"minClientVersion":"1.0.10","version":"future","iOS":"h10"},{"minClientVersion":"1.0.2","version":"v2","iOS":"h2"},{"minClientVersion":"1.0.3","version":"v3","iOS":"h3"}]}"#;
    assert_eq!(select(raw, "1.0.3").unwrap(), ("v3".into(), "h3".into()));
    assert!(select(raw, "1.0.1").is_err());
    assert!(select(r#"{"version":"../escape","iOS":"abc"}"#, "1.0.3").is_err());
    assert!(select(r#"{"live":[],"version":"fallback","iOS":"abc"}"#, "1.0.3").is_err());
    assert_eq!(
        select(r#"{"version":"v1","iOS":"abc"}"#, "1.0.3").unwrap(),
        ("v1".into(), "abc".into())
    );
}

#[test]
fn dotted_resource_versions_remain_single_safe_path_components() {
    assert_eq!(
        select(r#"{"version":"2.3.4.567","iOS":"hash"}"#, "1.0.3")
            .unwrap()
            .0,
        "2.3.4.567"
    );
    for value in [".", "..", "../x", "x/y", "%2e%2e", "x?y", "x#y"] {
        let raw = json!({"version": value, "iOS": "hash"}).to_string();
        assert!(select(&raw, "1.0.3").is_err());
    }
}

#[test]
fn resource_selector_uses_requested_platform_and_never_substitutes_ios() {
    let raw = r#"{"version":"r1","iOS":"ios-hash","Android":"android-hash"}"#;
    assert_eq!(
        catalog::select_platform(raw, "1.0.1", Platform::Android).unwrap(),
        ("r1".into(), "android-hash".into())
    );
    assert!(catalog::select_platform(
        r#"{"version":"r1","iOS":"ios-hash"}"#,
        "1.0.1",
        Platform::Android
    )
    .is_err());
    assert!(catalog::select_platform("unknown", "1.0.1", Platform::Android).is_err());
}

#[tokio::test]
async fn catalog_hash_fetch_honors_the_overall_update_deadline() {
    let app = axum::Router::new().fallback(|| async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        "0123456789abcdef0123456789abcdef"
    });
    let (origin, server) = peer_http_server(app).await;
    let network = sirius_net::download::Network {
        request_timeout_ms: 60_000,
        update_timeout_seconds: 1,
        attempts: 1,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = crate::catalog::fetch_catalog_hash(
        &reqwest::Client::new(),
        &network,
        &format!("{origin}/asset/Android/catalog_1.0.0.104.hash"),
        None,
    )
    .await;
    assert!(matches!(result, Err(AppError::SnapshotUnavailable)));
    assert!(started.elapsed() < Duration::from_secs(5));
    server.abort();
}
