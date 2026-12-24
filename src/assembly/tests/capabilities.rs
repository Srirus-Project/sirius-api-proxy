//! The internal tokens that open one route each.

use super::routes::{complete, expected, multi, paths, prefix, send, single, ROUTES, TOKENS};
use crate::{
    assembly::fixtures::{client, region_around},
    config::{
        fixtures::{config, master_sync_settings, pool_config, regional_config},
        Config, DeploymentConfig, InternalTokenEnvs,
    },
};
use axum::{body::Body, http::Request, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sirius_core::region::Region;
use sirius_http::error::json_client_errors;
use sirius_internal::capability::{Capability, InternalTokens};
use sirius_testkit::{
    capture::logged,
    env::TempEnv,
    game_server::{fixture, Reply},
};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tower::ServiceExt;

/// What a narrow token is called here and the only route that it opens.
const NARROW: [(&str, &str); 2] = [
    ("read", "/resources/snapshot"),
    ("notify", "/master-data/sync"),
];
const SYNC: &str = "/internal/v1/master-data/sync";

/// Gives `config` both tokens, with the region behind their names.
fn narrowed(mut config: Config) -> Config {
    let variable = |kind: &str| {
        let token = format!("{kind}-{}", config.region.name());
        Some(TempEnv::new("SIRIUS_TEST_NARROW", token).keep())
    };
    config.internal_token_envs = InternalTokenEnvs {
        resource_read: variable("read"),
        master_notify: variable("notify"),
    };
    config
}

/// Every route with every token, each time with a method that no route has: 405 says that the token
/// opens the route, and no handler runs.
#[tokio::test]
async fn a_narrow_token_opens_one_route_of_its_region_and_no_token_loses_one() {
    let state = tempfile::tempdir().unwrap();
    let regions = [Region::Jp, Region::Hk].map(|r| narrowed(complete(r, state.path())));
    let app = multi(regions.into());
    assert_eq!(paths(&app), expected(&["jp", "hk"]));
    let mut opened = Vec::new();
    for region in ["jp", "hk"] {
        for (kind, _, path) in ROUTES {
            let full = prefix(kind, region) + path;
            assert_eq!(send(&app, "DELETE", &full, None).await.status(), 401);
            for owner in ["jp", "hk"] {
                let narrow = NARROW.map(|(name, _)| name);
                for name in TOKENS.into_iter().chain(narrow) {
                    let token = format!("{name}-{owner}");
                    let own =
                        name == kind || (kind == "internal" && NARROW.contains(&(name, path)));
                    let expected = if own && owner == region { 405 } else { 401 };
                    let answer = send(&app, "DELETE", &full, Some(&token)).await;
                    assert_eq!(answer.status(), expected, "{full} with {token}");
                    if answer.status() == 405 && narrow.contains(&name) {
                        opened.push(format!("{token} {path}"));
                    }
                }
            }
        }
    }
    let mut every = ["jp", "hk"]
        .map(|region| NARROW.map(|(name, path)| format!("{name}-{region} {path}")))
        .concat();
    every.sort();
    opened.sort();
    assert_eq!(opened, every);
}

/// The variables exist, and nothing names them.
#[tokio::test]
async fn a_narrow_token_that_is_not_configured_opens_nothing() {
    narrowed(regional_config(Region::Jp));
    let app = single(regional_config(Region::Jp));
    for (name, path) in NARROW {
        let path = prefix("internal", "") + path;
        for (token, expected) in [(format!("{name}-jp"), 401), ("internal-jp".into(), 405)] {
            let answer = send(&app, "DELETE", &path, Some(&token)).await;
            assert_eq!(answer.status(), expected, "{path} with {token}");
        }
    }
}

/// Posts `body` and tells whether somebody has read it.
async fn announce(app: &Router, token: &str, body: Vec<u8>) -> (u16, Value, bool) {
    let read = Arc::new(AtomicBool::new(false));
    let seen = read.clone();
    let chunk = futures::stream::once(async move {
        seen.store(true, Ordering::Relaxed);
        Ok::<_, std::io::Error>(body)
    });
    let request = Request::post(SYNC)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from_stream(chunk))
        .unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let bytes = answer.into_body().collect().await.unwrap().to_bytes();
    let document = serde_json::from_slice(&bytes).unwrap();
    (status, document, read.load(Ordering::Relaxed))
}

#[tokio::test]
async fn the_token_is_judged_before_anybody_reads_the_announcement() {
    let root = tempfile::tempdir().unwrap();
    let mut consumer = narrowed(regional_config(Region::Jp));
    consumer.master_directory = Some(root.path().join("master"));
    consumer.master_sync = Some(master_sync_settings("http://127.0.0.1:9".into()));
    let scope = consumer.scope();
    let app = json_client_errors(single(consumer));
    let hint = json!({"scope": scope, "content_sha256": "0".repeat(64)}).to_string();
    let largest = format!("{hint:<4096}");
    let too_long = largest.clone() + " ";
    let unauthorized = json!({"error":"authentication required","code":"unauthorized"});
    for token in ["read-jp", "public-jp", "notify-hk", ""] {
        for body in [&hint, "no JSON", &too_long] {
            let answer = announce(&app, token, body.into()).await;
            assert_eq!(answer, (401, unauthorized.clone(), false), "{token}");
        }
    }
    for token in ["notify-jp", "internal-jp"] {
        for (body, expected) in [
            (&*hint, 202),
            (&largest, 202),
            (&too_long, 413),
            ("no JSON", 400),
        ] {
            let (status, _, read) = announce(&app, token, body.into()).await;
            assert_eq!((status, read), (expected, true), "{token}");
        }
    }
}

/// The asset updater needs no other change than its token.
#[tokio::test]
async fn the_token_of_an_asset_updater_reads_the_snapshot() {
    let version = Reply::version()
        .header("x-asset-version", r#"{"version":"r1","iOS":"hash1"}"#)
        .header("x-sirius-cred", "fixture-cdn-secret");
    let game = fixture(vec![version]).await;
    let client = client(&game, pool_config());
    let region = region_around(&config(), client.clone());
    client
        .call(sirius_core::rpc::VERSION, json!({}))
        .await
        .unwrap();
    let narrow = vec![(Capability::ResourceRead, "read".to_owned())];
    let tokens = InternalTokens::new("internal".into(), narrow);
    let app = sirius_api::router::internal(&region.state, "/internal/v1", &tokens);
    let mut documents = Vec::new();
    for token in ["internal", "read"] {
        let path = "/internal/v1/resources/snapshot";
        let answer = send(&app, "GET", path, Some(token)).await;
        assert_eq!(answer.status(), 200, "{token}");
        documents.push(answer.into_body().collect().await.unwrap().to_bytes());
    }
    assert_eq!(documents[0], documents[1]);
}

#[tokio::test]
async fn the_start_tells_which_routes_have_a_token_of_their_own() {
    let told = |config: Config| async move {
        let deployment = DeploymentConfig::Single(Box::new(Config {
            listen: Some("127.0.0.1:0".parse().unwrap()),
            ..config
        }));
        let (prepared, lines) = logged(async { deployment.prepare().map(drop) }).await;
        prepared.unwrap();
        assert!(!lines.concat().contains("-jp"), "{lines:?}");
        let mut lines = lines;
        lines.retain(|line| line.contains("internal_token"));
        lines
    };
    let both = told(narrowed(regional_config(Region::Jp))).await;
    assert_eq!(both.len(), 2);
    for (line, name) in both.iter().zip(["resource_read", "master_notify"]) {
        let setting = format!("internal_token_envs.{name}");
        for part in ["INFO", "internal_token_narrow", "region=\"jp\"", &setting] {
            assert!(line.contains(part), "{part} in {line}");
        }
    }
    assert!(told(regional_config(Region::Jp)).await.is_empty());
}
