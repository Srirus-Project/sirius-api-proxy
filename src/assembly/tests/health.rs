//! What a monitoring system reads about the regions of a service.

use crate::{
    assembly::{
        fixtures::{api_region, master_updater},
        prepare_registry,
    },
    config::{
        fixtures::{pool_config, regional_config, registry_owner_config, remote_master_config},
        Config, DeploymentConfig, MultiConfig, VERSION,
    },
};
use axum::Router;
use serde_json::json;
use sirius_core::region::Region;
use sirius_http::health::regions::{self, Access};
use sirius_internal::health::{Probe, Probes};
use sirius_master::fixtures::{master_fixture, remote_master_manifest};
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    game_server::{fixture, Reply},
    http::{get_json, negotiated},
};
use std::{collections::BTreeMap, sync::Arc};

const PATH: &str = "/health/regions";

fn deployment(root: Option<Access>, region: Option<Access>) -> DeploymentConfig {
    let section = |access| regions::Config { access };
    let configs = [Region::Jp, Region::Hk].map(|name| Config {
        region_health: region.map(section),
        ..regional_config(name)
    });
    let configs = configs.map(|c| (c.region.name().to_owned(), c));
    DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: Some(sirius_http::compression::Config { enabled: true }),
        metrics: None,
        region_health: root.map(section),
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::from(configs),
    }))
}
fn service(access: Option<Access>) -> Router {
    deployment(access, None).prepare().unwrap().router
}
async fn status(app: &Router, path: &str, token: &str) -> u16 {
    let token = format!("Bearer {token}");
    let headers = [("authorization", token.as_str())];
    negotiated(app, "GET", path, &headers).await.0
}

#[tokio::test]
async fn the_section_opens_the_route_for_everybody_or_for_internal_tokens() {
    let app = service(None);
    for token in ["", "internal-jp"] {
        assert_eq!(status(&app, PATH, token).await, 404);
    }
    let app = service(Some(Access::Public));
    let (code, document) = get_json(&app, PATH, "").await;
    let quiet = json!({"state":"not_observed","reasons":[],"maintenance":false,
        "last_success_at":null,"workers":{}});
    let regions = json!({ "jp": quiet, "hk": quiet });
    assert_eq!(code, 200);
    assert_eq!(document, json!({"status":"ok","regions":regions}));
    // Unlike the answers of the API around it, this one is never compressed.
    let wanted = [("accept-encoding", "gzip, zstd")];
    let (_, headers, _) = negotiated(&app, "GET", PATH, &wanted).await;
    assert!(!headers.contains_key("content-encoding") && !headers.contains_key("vary"));

    let app = service(Some(Access::Internal));
    for (token, expected) in [
        ("internal-jp", 200),
        ("internal-hk", 200),
        ("public-jp", 401),
        ("public-hk", 401),
        ("", 401),
    ] {
        assert_eq!(status(&app, PATH, token).await, expected, "{token}");
    }
    // The token of the one region still opens nothing of the other one.
    let other = "/internal/v1/hk/nodes";
    assert_eq!(status(&app, other, "internal-jp").await, 401);
}

/// The process has one document about all regions.
#[test]
fn the_section_belongs_to_the_deployment_and_not_to_a_region() {
    let refused = deployment(None, Some(Access::Public)).validate();
    assert_eq!(
        refused.unwrap_err().to_string(),
        "regions.hk.region_health: belongs at the root of the file\n\
         regions.jp.region_health: belongs at the root of the file"
    );
}

/// Whoever restarts the service when `/health` fails must not notice anything.
#[tokio::test]
async fn the_document_about_the_process_stays_as_it_is() {
    let mut registry = registry_owner_config("http://127.0.0.1:9".into(), "master".into());
    let quiet = prepare_registry(&registry).unwrap().router;
    registry.region_health = Some(regions::Config {
        access: Access::Public,
    });
    let open = prepare_registry(&registry).unwrap().router;
    for (name, apps) in [
        (
            "sirius-api-proxy",
            [None, Some(Access::Public), Some(Access::Internal)]
                .map(service)
                .to_vec(),
        ),
        ("sirius-master-registry", vec![quiet, open]),
    ] {
        for app in apps {
            let (status, headers, body) = negotiated(&app, "GET", "/health", &[]).await;
            assert_eq!(status, 200);
            let names = headers.keys().map(|name| name.as_str());
            assert_eq!(Vec::from_iter(names), ["content-type", "content-length"]);
            let body = String::from_utf8(body).unwrap();
            let (start, rest) = body.split_once(r#""uptime_secs":"#).unwrap();
            let end = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            assert_eq!(start, format!(r#"{{"service":"{name}","status":"ok","#));
            assert_eq!(end, format!(r#","version":"{VERSION}"}}"#));
        }
    }
}

/// A region with everything that must not be told, whose updates fail and work again.
#[tokio::test]
async fn updates_that_keep_failing_degrade_a_region_until_one_succeeds() {
    let root = tempfile::tempdir().unwrap();
    let missing = || Reply {
        http_status: 404,
        ..cdn_reply(Vec::new())
    };
    let cdn = cdn_fixture(vec![
        missing(),
        missing(),
        missing(),
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let credential = || Reply::version().header("x-sirius-cred", "fixture-cdn-secret");
    let game = fixture(vec![credential(); 5]).await;
    let mut cfg = remote_master_config(&cdn, root.path());
    cfg.accounts = pool_config().accounts;
    let region = api_region(&game, cfg.clone());
    let updater = master_updater(&cfg, &region).unwrap();
    let state = Arc::new(region.state);
    let probe: Probe = Arc::new(move || {
        let state = state.clone();
        Box::pin(async move { state.health(None).await })
    });
    let probes = Probes::from_iter([("jp", probe)]);
    let app = regions::router(move || probes.clone().document(), None);
    for (failures, status) in [(1, "ok"), (2, "ok"), (3, "degraded"), (0, "ok")] {
        assert_eq!(updater.update_once().await.is_ok(), failures == 0);
        let (_, document) = get_json(&app, PATH, "").await;
        assert_eq!(document["status"], status, "{failures}");
        let jp = &document["regions"]["jp"];
        let reasons = match status {
            "ok" => json!([]),
            _ => json!(["master_update_failing"]),
        };
        assert_eq!(jp["reasons"], reasons);
        let update = &jp["workers"]["master_update"];
        assert_eq!(update["consecutive_failures"], failures);
        assert_eq!(update["last_success_at"].is_string(), failures == 0);
        // The game itself answers all the time.
        assert!(jp["last_success_at"].is_string());

        let text = document.to_string();
        for hidden in [
            "one",
            "two",
            "player",
            "secret",
            "master-fixture",
            "1.0.3",
            "127.0.0.1",
            "release",
            "iOS",
        ] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }
}
