//! Documents of the service itself: health, regions, protocol, nodes and accounts.

use crate::{
    assembly::fixtures::{api_region, service_routes},
    config::{
        fixtures::{config, global_snapshot_config, pool_config, regional_config, routing_target},
        Config,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Map, Value};
use sirius_core::region::Region;
use sirius_testkit::{
    contracts::{assert_recorded, recorded_json, stable},
    game_server::{fixture, Reply},
    http::get_json,
    replies::global_version_reply,
};
use tower::ServiceExt;

const RECORD: &str = "status-service.json";

/// The answer of a client with this configuration. Only the version call contacts a game.
async fn answer(cfg: Config, path: &str, replies: Vec<Reply>) -> Value {
    let game = fixture(replies).await;
    let app = service_routes(&api_region(&game, cfg));
    let token = if path.starts_with("/internal") {
        "internal"
    } else {
        "api"
    };
    let (status, document) = get_json(&app, path, token).await;
    json!({"status": status, "body": stable(document)})
}

#[tokio::test]
async fn health_document_is_recorded() {
    let mut answer = answer(config(), "/health", vec![]).await;
    let body = &mut answer["body"];
    assert_eq!(body["version"].take(), env!("CARGO_PKG_VERSION"));
    assert!(body["uptime_secs"].take().is_u64());
    assert_recorded(RECORD, "health", &answer);
}

#[tokio::test]
async fn region_documents_are_recorded() {
    let mut documents = Map::new();
    for region in [Region::Jp, Region::En] {
        let answer = answer(regional_config(region), "/api/v1/regions", vec![]).await;
        documents.insert(region.name().into(), answer);
    }
    assert_recorded(RECORD, "regions", &documents.into());
}

/// Not only the parsed document: the text itself is what a client may have stored.
#[tokio::test]
async fn region_documents_keep_their_bytes() {
    let game = fixture(vec![]).await;
    let recorded = recorded_json(RECORD);
    for region in [Region::Jp, Region::En] {
        let app = api_region(&game, regional_config(region)).router("api", "internal");
        let request = Request::get("/api/v1/regions")
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap();
        let body = app.oneshot(request).await.unwrap().into_body();
        let bytes = body.collect().await.unwrap().to_bytes();
        let expected = &recorded["regions"][region.name()]["body"];
        assert_eq!(std::str::from_utf8(&bytes).unwrap(), expected.to_string());
    }
}

/// Both families with their default bundle. The fingerprints are the independent vectors.
#[tokio::test]
async fn protocol_documents_are_recorded() {
    let mut documents = Map::new();
    for region in [Region::Jp, Region::En] {
        let answer = answer(regional_config(region), "/internal/v1/protocol", vec![]).await;
        documents.insert(region.name().into(), answer);
    }
    assert_recorded(RECORD, "protocol", &documents.into());
}

#[tokio::test]
async fn system_documents_are_recorded() {
    let asset = r#"{"version":"1.3.1","iOS":"0123456789abcdef0123456789abcdef"}"#;
    let mut failed = Reply::version();
    failed.trailers.insert("grpc-status", "13".parse().unwrap());
    let mut documents = Map::new();
    for (name, cfg, reply) in [
        (
            "jp",
            config(),
            Reply::version().header("x-asset-version", asset),
        ),
        (
            "en",
            regional_config(Region::En),
            global_version_reply("1.0.0.100", "1.0.0.104"),
        ),
        ("unavailable", config(), failed),
    ] {
        let answer = answer(cfg, "/api/v1/system", vec![reply]).await;
        documents.insert(name.into(), answer);
    }
    assert_recorded(RECORD, "system", &documents.into());
}

#[tokio::test]
async fn node_and_account_documents_are_recorded() {
    let mut routed = config();
    routed.node_routing = Some(sirius_routing::Config {
        targets: vec![routing_target("other", "http://127.0.0.1:1".into(), 10)],
        ..Default::default()
    });
    let mut documents = Map::new();
    for (name, cfg, path) in [
        ("nodes_disabled", config(), "/internal/v1/nodes"),
        ("nodes", routed, "/internal/v1/nodes"),
        ("accounts", pool_config(), "/internal/v1/accounts"),
        (
            "updater_disabled",
            config(),
            "/internal/v1/master-data/updater",
        ),
        ("git_disabled", config(), "/internal/v1/master-data/git"),
        (
            "database_disabled",
            config(),
            "/internal/v1/master-data/database",
        ),
        (
            "snapshot_before_the_first_version",
            config(),
            "/internal/v1/resources/snapshot",
        ),
        (
            "global_snapshot_before_the_first_version",
            global_snapshot_config(Region::En, "http://127.0.0.1:1"),
            "/internal/v1/resources/snapshot",
        ),
    ] {
        documents.insert(name.into(), answer(cfg, path, vec![]).await);
    }
    assert_recorded(RECORD, "idle", &documents.into());
}
