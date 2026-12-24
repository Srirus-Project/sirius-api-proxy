//! A service whose internal routes have an address of their own.

use super::routes::{complete, expected, multi_config, paths, prefix, send, ROUTES, TOKENS};
use crate::{
    assembly::Prepared,
    config::{fixtures::regional_config, DeploymentConfig, MultiConfig},
};
use axum::Router;
use http_body_util::BodyExt;
use sirius_core::region::Region;
use sirius_http::{
    access_log,
    health::regions::{self, Access},
    metrics,
};
use sirius_telemetry::sink::Output;
use sirius_testkit::env::TempEnv;
use std::{collections::BTreeSet, path::Path};

const PUBLIC: &str = "127.0.0.1:9999";
const INTERNAL: &str = "127.0.0.1:9998";

fn prepare(config: MultiConfig) -> Prepared {
    let deployment = DeploymentConfig::Multi(Box::new(config));
    deployment.prepare_with(|_| Ok(())).unwrap()
}
/// JP and HK with everything, and with the internal routes at an address of their own.
fn separated(state: &Path) -> MultiConfig {
    let regions = [Region::Jp, Region::Hk].map(|region| complete(region, state));
    let token_env = TempEnv::new("SIRIUS_TEST_SEPARATED", "metrics").keep();
    MultiConfig {
        listen: PUBLIC.parse().unwrap(),
        internal_listen: Some(INTERNAL.parse().unwrap()),
        metrics: Some(metrics::Config { token_env }),
        region_health: Some(regions::Config {
            access: Access::Internal,
        }),
        ..multi_config(regions.into())
    }
}
async fn status(app: &Router, method: &str, path: &str, token: &str) -> u16 {
    send(app, method, path, Some(token)).await.status().as_u16()
}

/// The answer is that for a path that nobody knows, also to somebody who has the token.
#[tokio::test]
async fn every_internal_route_is_at_the_second_address_and_nowhere_else() {
    let state = tempfile::tempdir().unwrap();
    let service = prepare(separated(state.path()));
    let internal = service.internal.unwrap();
    assert_eq!(service.listen, PUBLIC.parse().unwrap());
    assert_eq!(internal.listen, INTERNAL.parse().unwrap());

    let of = |public: bool| {
        let mut paths = BTreeSet::from(["/health".to_owned()]);
        for region in ["jp", "hk"] {
            let routes = ROUTES
                .iter()
                .filter(|(kind, ..)| (*kind == "public") == public);
            paths.extend(routes.map(|(kind, _, path)| prefix(kind, region) + path));
        }
        paths
    };
    assert_eq!(paths(&service.router), of(true));
    let mut second = of(false);
    second.extend(["/metrics", "/health/regions"].map(str::to_owned));
    assert_eq!(paths(&internal.router), second);

    let known = |kind: &str| match kind {
        "public" => (&service.router, &internal.router),
        _ => (&internal.router, &service.router),
    };
    for region in ["jp", "hk"] {
        for (kind, methods, path) in ROUTES {
            let path = prefix(kind, region) + path;
            let (here, there) = known(kind);
            for name in TOKENS {
                let token = format!("{name}-{region}");
                let expected = if name == kind { 405 } else { 401 };
                assert_eq!(status(here, "DELETE", &path, &token).await, expected);
                for method in methods.split(',').chain(["DELETE"]) {
                    let answer = send(there, method, &path, Some(&token)).await;
                    assert_eq!(answer.status(), 404, "{method} {path} with {token}");
                    assert!(answer.headers().get("www-authenticate").is_none());
                    let body = answer.into_body().collect().await.unwrap();
                    assert!(body.to_bytes().is_empty());
                }
            }
        }
    }
    for (path, token) in [("/metrics", "metrics"), ("/health/regions", "internal-jp")] {
        assert_eq!(status(&service.router, "GET", path, token).await, 404);
        assert_eq!(status(&internal.router, "GET", path, token).await, 200);
        assert_eq!(
            status(&internal.router, "GET", path, "public-jp").await,
            401
        );
    }
    for app in [&service.router, &internal.router] {
        assert_eq!(status(app, "GET", "/health", "").await, 200);
    }
}

/// Two addresses alone change no route: everything of the one service is still there once.
#[tokio::test]
async fn both_addresses_together_have_the_routes_of_one() {
    let state = tempfile::tempdir().unwrap();
    let mut config = separated(state.path());
    config.metrics = None;
    config.region_health = Some(regions::Config {
        access: Access::Public,
    });
    config.regions.retain(|name, _| name == "jp");
    let service = prepare(config);
    let (first, second) = (
        paths(&service.router),
        paths(&service.internal.unwrap().router),
    );
    let mut all = expected(&["jp"]);
    all.insert("/health/regions".into());
    assert_eq!(first.union(&second).cloned().collect::<BTreeSet<_>>(), all);
    let both: Vec<_> = first.intersection(&second).collect();
    assert_eq!(both, ["/health", "/health/regions"]);
}

#[tokio::test]
async fn both_addresses_write_to_the_same_access_log() {
    let state = tempfile::tempdir().unwrap();
    let file = state.path().join("access.log");
    let mut config = separated(state.path());
    config.access_log = Some(access_log::Config {
        output: Output::File {
            path: file.clone(),
            rotation: Default::default(),
            max_files: 1,
        },
        ..Default::default()
    });
    let service = prepare(config);
    let internal = service.internal.unwrap().router;
    let mut ids = BTreeSet::new();
    for (app, path) in [
        (&service.router, "/api/v1/jp/system"),
        (&service.router, "/internal/v1/jp/nodes"),
        (&internal, "/internal/v1/jp/nodes"),
        (&internal, "/api/v1/jp/system"),
    ] {
        let answer = send(app, "GET", path, None).await;
        ids.insert(
            answer.headers()["x-request-id"]
                .to_str()
                .unwrap()
                .to_owned(),
        );
        answer.into_body().collect().await.unwrap();
    }
    assert_eq!(ids.len(), 4);
    // The log is written when the last of its users is gone.
    drop((service.router, internal));
    let directory = std::fs::read_dir(state.path()).unwrap();
    let written: String = directory
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains("access.log"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect();
    let records = written.lines().map(|line| {
        let record: serde_json::Value = serde_json::from_str(line).unwrap();
        (record["route"].clone(), record["status"].clone())
    });
    let expected = [
        ("/api/v1/jp/system", 401),
        ("<unmatched>", 404),
        ("/internal/v1/jp/nodes", 401),
        ("<unmatched>", 404),
    ]
    .map(|(route, status)| (route.into(), status.into()));
    assert_eq!(Vec::from_iter(records), expected);
}

#[test]
fn two_addresses_that_overlap_are_refused() {
    let state = tempfile::tempdir().unwrap();
    let refused = |listen: Option<&str>, internal: &str| {
        let mut multi = separated(state.path());
        let mut single = regional_config(Region::Jp);
        if let Some(listen) = listen {
            multi.listen = listen.parse().unwrap();
        }
        single.listen = listen.map(|listen| listen.parse().unwrap());
        multi.internal_listen = Some(internal.parse().unwrap());
        single.internal_listen = multi.internal_listen;
        let several = DeploymentConfig::Multi(Box::new(multi)).validate();
        let one = DeploymentConfig::Single(Box::new(single)).validate();
        let several = several.err().map(|error| error.to_string());
        assert_eq!(several, one.err().map(|error| error.to_string()));
        if let Some(text) = &several {
            let start = "internal_listen: must be another address than listen; ";
            assert!(text.starts_with(start) && !text.contains('\n'), "{text}");
        }
        several.is_some()
    };
    for (listen, internal, expected) in [
        // Without `listen` a single region has this address.
        (None, PUBLIC, true),
        (None, INTERNAL, false),
        (Some(PUBLIC), PUBLIC, true),
        (Some("0.0.0.0:9999"), PUBLIC, true),
        (Some(PUBLIC), "0.0.0.0:9999", true),
        (Some("[::]:9999"), PUBLIC, true),
        (Some("0.0.0.0:9999"), "0.0.0.0:9998", false),
    ] {
        assert_eq!(refused(listen, internal), expected, "{listen:?} {internal}");
    }
}

/// A process has its addresses once.
#[test]
fn a_region_has_no_address_of_its_own() {
    let state = tempfile::tempdir().unwrap();
    let mut config = separated(state.path());
    let jp = config.regions.get_mut("jp").unwrap();
    jp.internal_listen = Some("127.0.0.1:9997".parse().unwrap());
    let refused = DeploymentConfig::Multi(Box::new(config)).validate();
    let expected = "regions.jp.internal_listen: belongs at the root of the file";
    assert_eq!(refused.unwrap_err().to_string(), expected);
}
