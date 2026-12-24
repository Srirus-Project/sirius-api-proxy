//! Response compression of assembled services.

use crate::config::{
    fixtures::{compression_on, regional_config},
    DeploymentConfig,
};
use hyper::Request;
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_game::GameClient;
use sirius_internal::executor::LocalExecutor;
use sirius_master::{fixtures::large_registry_fixture, published::PublishedManifest};
use sirius_testkit::{
    http::{body, decoded, negotiated, varies_on_encoding},
    peer::peer_request,
};
use std::collections::BTreeMap;
use tower::ServiceExt;

#[tokio::test]
async fn public_api_compression_routing_and_conditional_revalidation() {
    let (_root, output, receipt, table) = large_registry_fixture();
    let sha = sirius_core::digest::digest(&table);
    let mut cfg = regional_config(Region::Jp);
    cfg.master_directory = Some(output);
    cfg.http_compression = compression_on();
    // Every route below is served locally; the configured game endpoint is never contacted.
    let app = DeploymentConfig::Single(Box::new(cfg))
        .prepare()
        .unwrap()
        .router;
    let public = ("authorization", "Bearer public-jp");
    let pinned = format!(
        "/api/v1/master-data/snapshots/{}/tables/MasterFixture/{sha}",
        receipt.snapshot
    );
    for (path, coding) in [
        (pinned.as_str(), "gzip"),
        ("/api/v1/master-data/tables/MasterFixture", "zstd"),
    ] {
        let (status, headers, bytes) =
            negotiated(&app, "GET", path, &[public, ("accept-encoding", coding)]).await;
        assert_eq!(status, 200, "{path}");
        assert_eq!(headers["content-encoding"], coding);
        assert_eq!(decoded(&headers, &bytes), table);
        assert!(headers.get("content-length").is_none());
        assert!(varies_on_encoding(&headers));
        assert_eq!(headers["x-master-version"], "fixture-v1");
        let weak = format!("W/\"{sha}\"");
        assert_eq!(headers["etag"], weak.as_str());
        // The weak validator revalidates; the empty 304 keeps the strong tag.
        let (status, headers, bytes) = negotiated(
            &app,
            "GET",
            path,
            &[
                public,
                ("accept-encoding", coding),
                ("if-none-match", &weak),
            ],
        )
        .await;
        assert_eq!(status, 304, "{path}");
        assert!(bytes.is_empty());
        assert!(headers.get("content-encoding").is_none());
        assert_eq!(headers["etag"], format!("\"{sha}\"").as_str());
        assert!(varies_on_encoding(&headers));
        // A client without Accept-Encoding sees 1.2.x bytes and the strong tag.
        let (status, headers, bytes) = negotiated(&app, "GET", path, &[public]).await;
        assert_eq!(status, 200);
        assert!(headers.get("content-encoding").is_none());
        assert_eq!(bytes, table);
        assert_eq!(headers["etag"], format!("\"{sha}\"").as_str());
        assert!(varies_on_encoding(&headers));
    }
    let manifest = "/api/v1/master-data/manifest";
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        manifest,
        &[public, ("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, 200);
    assert!(varies_on_encoding(&headers));
    let published: PublishedManifest = serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
    assert_eq!(published.files[0].sha256, sha);
    let etag = headers["etag"].to_str().unwrap();
    assert_eq!(
        negotiated(&app, "GET", manifest, &[public, ("if-none-match", etag)])
            .await
            .0,
        304
    );
    // Bundles stay identity with an exact length.
    let (status, headers, bytes) = negotiated(
        &app,
        "GET",
        "/api/v1/master-data/bundle",
        &[public, ("accept-encoding", "gzip, zstd")],
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "application/x-tar");
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    assert_eq!(headers["content-length"], bytes.len().to_string().as_str());
    // Unauthenticated requests never cost encoder work.
    let (status, headers, _) = negotiated(
        &app,
        "GET",
        "/api/v1/master-data/tables/MasterFixture",
        &[("accept-encoding", "gzip")],
    )
    .await;
    assert_eq!(status, 401);
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    // Health and internal routes are never wrapped.
    for (path, token) in [
        ("/health", None),
        ("/internal/v1/nodes", Some("Bearer internal-jp")),
        ("/internal/v1/accounts", Some("Bearer internal-jp")),
        ("/internal/v1/protocol", Some("Bearer internal-jp")),
    ] {
        let mut headers = vec![("accept-encoding", "gzip, zstd")];
        headers.extend(token.map(|t| ("authorization", t)));
        let (status, headers, _) = negotiated(&app, "GET", path, &headers).await;
        assert_eq!(status, 200, "{path}");
        assert!(headers.get("content-encoding").is_none(), "{path}");
        assert!(headers.get("vary").is_none(), "{path}");
    }
}

#[tokio::test]
async fn multi_region_compression_is_root_only_and_peer_stays_identity() {
    use crate::config::MultiConfig;
    use sirius_core::error::AppError;
    let mut jp = regional_config(Region::Jp);
    let peer = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&peer, "compression-peer");
    jp.peer_token_env = Some(peer);
    let identity = GameClient::new(jp.game_settings())
        .unwrap()
        .identity()
        .unwrap();
    let mut m = MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: compression_on(),
        metrics: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        regions: BTreeMap::from([
            ("jp".into(), jp),
            ("hk".into(), regional_config(Region::Hk)),
        ]),
    };
    let app = DeploymentConfig::Multi(Box::new(m.clone()))
        .prepare()
        .unwrap()
        .router;
    for region in ["jp", "hk"] {
        let (status, headers, bytes) = negotiated(
            &app,
            "GET",
            &format!("/api/v1/{region}/regions"),
            &[
                ("authorization", &format!("Bearer public-{region}")),
                ("accept-encoding", "gzip"),
            ],
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-encoding"], "gzip");
        assert!(varies_on_encoding(&headers));
        let body: Value = serde_json::from_slice(&decoded(&headers, &bytes)).unwrap();
        assert_eq!(body["selected"], region);
    }
    // The peer wire stays identity for 1.2.x callers: a mismatched identity is answered
    // locally without any game call.
    let mut identity = identity;
    identity.protocol_sha256 = "0".repeat(64);
    let payload = peer_request(identity, json!({"type":"version"}));
    let response = app
        .clone()
        .oneshot(
            Request::post("/internal/v1/jp/peer/query")
                .header("authorization", "Bearer compression-peer")
                .header("content-type", "application/json")
                .header("accept-encoding", "gzip, zstd")
                .body(axum::body::Body::from(
                    serde_json::to_vec(&payload).unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert!(response.headers().get("content-encoding").is_none());
    assert!(response.headers().get("vary").is_none());
    assert_eq!(
        body(response).await["outcome"]["kind"]["type"],
        "identity_mismatch"
    );
    // A region-level setting is rejected; the setting is deployment-wide.
    m.regions.get_mut("hk").unwrap().http_compression = compression_on();
    match DeploymentConfig::Multi(Box::new(m)).validate() {
        Err(AppError::Config(message)) => assert!(message.contains("http_compression")),
        _ => panic!("region-level http_compression must be rejected"),
    }
}
