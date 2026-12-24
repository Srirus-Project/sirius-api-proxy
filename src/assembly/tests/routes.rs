//! The routes of an assembled service and the token that each of them takes.

use crate::{
    assembly::fixtures::{client, region_around, service_routes},
    config::{
        fixtures::{config, regional_config},
        Config, DeploymentConfig, MultiConfig,
    },
};
use axum::{body::Body, response::Response, Router};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use sirius_core::{error::AppError, region::Region};
use sirius_dispatch::config;
use sirius_http::{
    compression,
    health::regions::{self, Access},
    metrics,
};
use sirius_testkit::{env::TempEnv, game_server::fixture, http::negotiated};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use tower::ServiceExt;

const GET: &str = "GET,HEAD";
const POST: &str = "POST";

/// The kinds of tokens. A region has a token of each.
pub(super) const TOKENS: [&str; 3] = ["public", "internal", "peer"];

/// Every route of a region that has everything: the kind of its token, what it answers to, and its
/// path below the prefix of the region.
pub(super) const ROUTES: [(&str, &str, &str); 43] = [
    ("public", GET, "/announcements"),
    ("public", GET, "/announcements/{id}"),
    (
        "public",
        GET,
        "/challenge-songs/{challenge_song_id}/rankings",
    ),
    ("public", GET, "/events/{event_id}/players/{player_id}/deck"),
    ("public", GET, "/events/{event_id}/rankings"),
    ("public", GET, "/master-data"),
    ("public", GET, "/master-data/bundle"),
    ("public", GET, "/master-data/by-hash/{hash}/bundle"),
    ("public", GET, "/master-data/by-hash/{hash}/manifest"),
    (
        "public",
        GET,
        "/master-data/database/by-hash/{hash}/manifest",
    ),
    (
        "public",
        GET,
        "/master-data/database/by-hash/{hash}/tables/{table}",
    ),
    ("public", GET, "/master-data/database/history"),
    ("public", GET, "/master-data/database/manifest"),
    ("public", GET, "/master-data/history"),
    ("public", GET, "/master-data/manifest"),
    ("public", GET, "/master-data/snapshots/{snapshot}/manifest"),
    (
        "public",
        GET,
        "/master-data/snapshots/{snapshot}/tables/{table}/{hash}",
    ),
    ("public", GET, "/master-data/tables/{table}"),
    ("public", GET, "/players/by-profile-id/{profile_id}"),
    ("public", GET, "/regions"),
    ("public", GET, "/servers"),
    ("public", GET, "/songs/{song_id}/rankings"),
    ("public", GET, "/system"),
    ("internal", GET, "/account"),
    ("internal", GET, "/account/player-data"),
    ("internal", GET, "/accounts"),
    ("internal", GET, "/accounts/{name}/identity"),
    ("internal", GET, "/accounts/{name}/player-data"),
    ("internal", POST, "/accounts/reload"),
    ("internal", GET, "/asset-dispatch/entries"),
    ("internal", GET, "/asset-dispatch/entries/{key}"),
    ("internal", POST, "/asset-dispatch/entries/{key}/adopt"),
    ("internal", POST, "/asset-dispatch/entries/{key}/archive"),
    ("internal", GET, "/asset-dispatch/status"),
    ("internal", GET, "/master-data/database"),
    ("internal", GET, "/master-data/git"),
    ("internal", POST, "/master-data/sync"),
    ("internal", GET, "/master-data/updater"),
    ("internal", GET, "/nodes"),
    ("internal", GET, "/protocol"),
    ("internal", POST, "/protocol/reload"),
    ("internal", GET, "/resources/snapshot"),
    ("peer", POST, "/peer/query"),
];

/// Where the routes of a kind are. `region` is empty where a service has only one.
pub(super) fn prefix(kind: &str, region: &str) -> String {
    let root = match kind {
        "public" => "/api/v1",
        _ => "/internal/v1",
    };
    match region {
        "" => root.into(),
        region => format!("{root}/{region}"),
    }
}

/// A region with the routes that are not there by default: those for peers and for its dispatcher.
pub(super) fn complete(region: Region, state: &Path) -> Config {
    let variable = |kind: &str| {
        let token = format!("{kind}-{}", region.name());
        TempEnv::new("SIRIUS_TEST_ROUTES", token).keep()
    };
    let mut config = regional_config(region);
    config.peer_token_env = Some(variable("peer"));
    config.asset_dispatch = Some(config::Config {
        state_directory: state.join(region.name()),
        interval_seconds: 10,
        request_timeout_ms: 1000,
        history_capacity: 10,
        targets: vec![config::Target {
            user_agent: None,
            origin: "http://127.0.0.1:9".into(),
            token_env: variable("updater"),
            allow_http: true,
            profile: "full".into(),
            profile_revision: "1".into(),
            require_full_catalog: true,
            require_full_export: true,
            require_publication: false,
        }],
    });
    config
}
pub(super) fn single(config: Config) -> Router {
    let mut config = config;
    config.listen = Some("127.0.0.1:0".parse().unwrap());
    let deployment = DeploymentConfig::Single(Box::new(config));
    deployment.prepare().unwrap().router
}
pub(super) fn multi(configs: Vec<Config>) -> Router {
    multi_with(configs, None, None)
}
fn multi_with(
    configs: Vec<Config>,
    metrics: Option<metrics::Config>,
    region_health: Option<regions::Config>,
) -> Router {
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        metrics,
        region_health,
        ..multi_config(configs)
    }));
    deployment.prepare_with(|_| Ok(())).unwrap().router
}
pub(super) fn multi_config(configs: Vec<Config>) -> MultiConfig {
    let regions = configs.into_iter().map(|c| (c.region.name().into(), c));
    MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: Some(compression::Config { enabled: true }),
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::from_iter(regions),
    }
}

/// The paths of a router. Its debug output is the only place where axum tells them.
pub(super) fn paths(router: &Router) -> BTreeSet<String> {
    let text = format!("{router:?}");
    let quoted = text.split('"').skip(1).step_by(2);
    let paths = quoted.filter(|text| text.starts_with('/'));
    // Two entries of its own fallback.
    let paths = paths.filter(|path| *path != "/" && !path.contains("__private__"));
    paths.map(str::to_owned).collect()
}
/// Those that a service with these regions must have.
pub(super) fn expected(regions: &[&str]) -> BTreeSet<String> {
    let of_a_region = |region: &&str| {
        let region = region.to_string();
        ROUTES.map(|(kind, _, path)| prefix(kind, &region) + path)
    };
    let mut paths: BTreeSet<_> = regions.iter().flat_map(of_a_region).collect();
    paths.insert("/health".into());
    paths
}

#[tokio::test]
async fn a_service_has_exactly_the_listed_routes() {
    let state = tempfile::tempdir().unwrap();
    let region = |region, name: &str| complete(region, &state.path().join(name));
    assert_eq!(
        paths(&single(region(Region::Jp, "single"))),
        expected(&[""])
    );
    let regions = [Region::Jp, Region::Hk].map(|r| region(r, "multi"));
    assert_eq!(paths(&multi(regions.into())), expected(&["jp", "hk"]));

    // Without the two sections their routes are not there at all.
    let mut fewer = expected(&[""]);
    fewer.retain(|path| !path.contains("/peer/") && !path.contains("/asset-dispatch/"));
    assert_eq!(fewer.len(), 1 + 23 + 14);
    assert_eq!(paths(&single(regional_config(Region::Jp))), fewer);
}

pub(super) async fn send(app: &Router, method: &str, path: &str, token: Option<&str>) -> Response {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = request.body(Body::empty()).unwrap();
    app.clone().oneshot(request).await.unwrap()
}

/// The check comes before the method, so a method that no route has tells the two cases apart without
/// running a handler.
#[tokio::test]
async fn every_route_takes_only_the_token_of_its_kind_and_region() {
    let state = tempfile::tempdir().unwrap();
    let regions = [Region::Jp, Region::Hk].map(|r| complete(r, state.path()));
    let app = multi(regions.into());
    let tokens = ["jp", "hk"].map(|region| TOKENS.map(|kind| format!("{kind}-{region}")));
    for region in ["jp", "hk"] {
        for (kind, methods, path) in ROUTES {
            let path = prefix(kind, region) + path;
            let own = format!("{kind}-{region}");
            let answer = send(&app, "DELETE", &path, Some(&own)).await;
            assert_eq!(answer.status(), 405, "{path}");
            assert_eq!(answer.headers()["allow"], methods, "{path}");
            let method = methods.split(',').next().unwrap();
            let others = tokens.as_flattened().iter().filter(|token| **token != own);
            for token in others.map(|t| Some(&**t)).chain([None, Some("")]) {
                for method in [method, "DELETE"] {
                    let answer = send(&app, method, &path, token).await;
                    assert_eq!(answer.status(), 401, "{method} {path} with {token:?}");
                }
            }
        }
    }
    assert_eq!(send(&app, "GET", "/health", None).await.status(), 200);
}

#[tokio::test]
async fn metrics_add_one_route_with_a_token_that_opens_no_other() {
    let state = tempfile::tempdir().unwrap();
    let regions = [Region::Jp, Region::Hk].map(|r| complete(r, state.path()));
    let app = multi(regions.clone().into());
    for token in [
        None,
        Some("metrics"),
        Some("public-jp"),
        Some("internal-jp"),
    ] {
        let absent = send(&app, "GET", "/metrics", token).await;
        let other = send(&app, "GET", "/anything", token).await;
        assert_eq!(absent.status(), 404);
        // The same as for every path that the service does not have.
        assert_eq!(absent.headers(), other.headers());
        assert!(absent.headers().get("x-request-id").is_none());
        assert!(absent
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty());
    }

    let token_env = TempEnv::new("SIRIUS_TEST_ROUTES", "metrics").keep();
    let section = metrics::Config { token_env };
    let app = multi_with(regions.into(), Some(section), None);
    let mut one_more = expected(&["jp", "hk"]);
    one_more.insert("/metrics".into());
    assert_eq!(paths(&app), one_more);
    let own = [
        ("authorization", "Bearer metrics"),
        ("accept-encoding", "gzip, zstd"),
    ];
    let (status, headers, text) = negotiated(&app, "GET", "/metrics", &own).await;
    assert_eq!(status, 200);
    // The answers around it are compressed.
    assert!(!headers.contains_key("content-encoding") && !headers.contains_key("vary"));
    let version = env!("CARGO_PKG_VERSION");
    let build =
        format!("sirius_build_info{{service=\"sirius-api-proxy\",version=\"{version}\"}} 1");
    let text = String::from_utf8(text).unwrap();
    assert!(text.lines().any(|line| line == build), "{text}");
    for region in ["jp", "hk"] {
        for kind in TOKENS {
            let token = format!("{kind}-{region}");
            let answer = send(&app, "GET", "/metrics", Some(&token)).await;
            assert_eq!(answer.status(), 401, "{token}");
        }
        for (kind, _, path) in ROUTES {
            let path = prefix(kind, region) + path;
            let answer = send(&app, "DELETE", &path, Some("metrics")).await;
            assert_eq!(answer.status(), 401, "{path}");
        }
    }
}

#[tokio::test]
async fn region_health_adds_one_route_for_the_whole_service() {
    let state = tempfile::tempdir().unwrap();
    let regions = [Region::Jp, Region::Hk].map(|r| complete(r, state.path()));
    let mut one_more = expected(&["jp", "hk"]);
    one_more.insert("/health/regions".into());
    let access = Access::Internal;
    let app = multi_with(regions.into(), None, Some(regions::Config { access }));
    assert_eq!(paths(&app), one_more);
    for region in ["jp", "hk"] {
        for kind in TOKENS {
            let token = format!("{kind}-{region}");
            let answer = send(&app, "GET", "/health/regions", Some(&token)).await;
            let expected = if kind == "internal" { 200 } else { 401 };
            assert_eq!(answer.status(), expected, "{token}");
        }
    }
}

#[tokio::test]
async fn http_auth_scope_validation_and_rpc_allowlist_block_before_upstream() {
    let f = fixture(vec![]).await;
    let c = client(&f, config());
    let app = service_routes(&region_around(&config(), c.clone()));
    for (path, token, expected) in [
        ("/health", "", 200),
        ("/api/v1/system", "", 401),
        ("/internal/v1/resources/snapshot", "api", 401),
        ("/api/cbt/system", "api", 404),
        ("/api/release/system", "api", 404),
        ("/internal/release/resource-snapshot", "internal", 404),
        ("/api/v2/system", "api", 404),
        ("/internal/v2/resources/snapshot", "internal", 404),
        ("/api/v1/profiles/1", "api", 404),
        ("/api/v1/music/1/ranking", "api", 404),
        ("/api/v1/players/by-profile-id/0", "api", 400),
        ("/api/v1/players/by-profile-id/1", "internal", 401),
        ("/api/v1/system", "internal", 401),
        ("/api/v1/announcements?tab=99", "api", 400),
        ("/api/v1/players/by-profile-id/1", "api", 503),
        ("/internal/v1/resources/snapshot", "internal", 503),
    ] {
        let request = Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap();
        assert_eq!(
            app.clone()
                .oneshot(request)
                .await
                .unwrap()
                .status()
                .as_u16(),
            expected,
            "{path}"
        );
    }
    let health = app
        .clone()
        .oneshot(
            Request::get("/health")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let health: Value =
        serde_json::from_slice(&health.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["service"], "sirius-api-proxy");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert!(health["uptime_secs"].is_u64());
    // Liveness only: no readiness, account, Master or upstream data joins the body.
    let mut keys: Vec<_> = health.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["service", "status", "uptime_secs", "version"]);
    assert!(matches!(
        c.call("/app.player.PlayerService/Register", json!({}))
            .await,
        Err(AppError::InvalidRequest)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}
