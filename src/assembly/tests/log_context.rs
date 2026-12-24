//! What the application log says about the request, the worker, the region and the account that an event
//! belongs to.

use crate::{
    assembly::{
        fixtures::{api_region, capture_application_log, global::env, service_routes},
        prepare_registry, spawn_registry,
    },
    config::{
        fixtures::{
            access_log_config, master_sync_settings, regional_config, registry_owner_config,
            routing_target, single_account_config,
        },
        DeploymentConfig, MultiConfig,
    },
};
use axum::Router;
use serde_json::{json, Value};
use sirius_core::{digest::digest, region::Region};
use sirius_http::{access_log::AccessLog, endpoints::Routes};
use sirius_testkit::{
    files::write_private,
    game_server::{fixture, Reply},
    http::{get_json, negotiated},
    replies::{ranking_reply, signal_reply},
    sdk::UID,
};
use std::{collections::BTreeMap, path::Path, time::Duration};
use tokio::{sync::watch, task::JoinHandle};

/// Nobody listens there.
const NOWHERE: &str = "http://127.0.0.1:9";

/// The routes of one region as the service answers them at its address.
fn served(region: Region, internal: Router, access: Option<&AccessLog>) -> Router {
    let routes = Routes {
        internal,
        ..Default::default()
    };
    let anywhere = ([127, 0, 0, 1], 0).into();
    let routes = routes.in_region(region.name());
    routes.at(anywhere, None, access).0.router
}

/// The fields of the events in the log so far. The last line may not be complete yet.
fn events(log: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(log).unwrap();
    let lines = text.split_inclusive('\n').filter(|l| l.ends_with('\n'));
    let lines = lines.map(|line| serde_json::from_str(line).unwrap());
    lines.map(|mut line: Value| line["fields"].take()).collect()
}
async fn wait_for_events(log: &Path, count: usize) {
    let started = std::time::Instant::now();
    while events(log).len() < count {
        assert!(started.elapsed() < Duration::from_secs(30));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
/// Lets the workers go on until the log has `count` events, and stops them.
async fn run_until(
    log: &Path,
    count: usize,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
) {
    wait_for_events(log, count).await;
    stop.send(true).unwrap();
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn regions_that_fail_at_the_same_time_are_told_apart() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let _capture = capture_application_log(&log);
    let regions = [Region::Jp, Region::Hk].map(|region| {
        let mut config = regional_config(region);
        config.master_directory = Some(root.path().join(region.name()));
        config.master_sync = Some(master_sync_settings(NOWHERE.into()));
        (region.name().into(), config)
    });
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::from(regions),
    }));
    let (stop, stopping) = watch::channel(false);
    let tasks = deployment.prepare().unwrap().workers.spawn(&stopping);
    run_until(&log, 3, stop, tasks).await;
    let mut events = events(&log);
    events.sort_by_key(|event| event["region"].as_str().unwrap().to_owned());
    let failed = |region: Region| {
        json!({
            "error_code": "request_failed",
            "event": "master_sync_failed",
            "message": "Master sync failed; installed snapshot retained",
            "region": region.name(),
            "stage": "manifest",
            "worker": "master_sync",
        })
    };
    // The variables are read before anything is built. Without this one only the CDN is out of reach.
    let unset = json!({
        "error_code": "credential_unavailable",
        "message": "environment variable UNSET_FIXTURE_CDN is not set; what needs it will fail",
        "region": "hk",
        "setting": "regions.hk.cdn_credential_env",
    });
    assert_eq!(events, [unset, failed(Region::Hk), failed(Region::Jp)]);
}

#[tokio::test]
async fn the_workers_of_a_registry_are_named() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let _capture = capture_application_log(&log);
    let config = registry_owner_config(NOWHERE.into(), root.path().join("master"));
    let prepared = prepare_registry(&config).unwrap();
    let (stop, stopping) = watch::channel(false);
    let region = config.scope.region;
    let tasks = spawn_registry(region, prepared.owner, prepared.notifier, &stopping);
    run_until(&log, 1, stop, tasks).await;
    let event = events(&log).remove(0);
    assert_eq!(event["worker"], "registry_owner");
    assert_eq!(event["region"], region.name());
}

/// The service as it is delivered, with and without the access log.
#[tokio::test]
async fn an_event_names_its_request_whether_requests_are_logged_or_not() {
    for access in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("application.log");
        let capture = capture_application_log(&log);
        let mut config = regional_config(Region::Jp);
        config.access_log = access.then(|| access_log_config(root.path().join("access.log")));
        config.node_routing = Some(sirius_routing::Config {
            targets: vec![routing_target("other", NOWHERE.into(), 1)],
            local_priority: None,
            ..Default::default()
        });
        let deployment = DeploymentConfig::Single(Box::new(config));
        let app = deployment.prepare().unwrap().router;
        let headers = [("authorization", "Bearer public-jp")];
        let mut ids = Vec::new();
        for player in ["1", "2"] {
            let path = format!("/api/v1/players/by-profile-id/{player}");
            let (status, headers, _) = negotiated(&app, "GET", &path, &headers).await;
            assert!(status >= 500, "{status}");
            ids.push(headers.get("x-request-id").cloned());
        }
        drop(capture);
        let mut events = events(&log);
        assert!(events.iter().all(|event| event["region"] == "jp"));
        // The parts of the region have said that they are there, but not for a request.
        let start = events.remove(0);
        assert_eq!(start["event"], "node_router_ready");
        assert!(start.get("request_id").is_none());
        assert_eq!(events.len(), 2, "{events:?}");
        assert_ne!(events[0]["request_id"], events[1]["request_id"]);
        for (event, id) in events.iter().zip(ids) {
            assert_eq!(event["event"], "node_unavailable");
            assert_eq!(event["route"], "/api/v1/players/by-profile-id/{profile_id}");
            let written = event["request_id"].as_str().unwrap();
            uuid::Uuid::parse_str(written).unwrap();
            // The caller learns it only with the access log, as before.
            let id = id.map(|id| id.to_str().unwrap().to_owned());
            assert_eq!(id.as_deref(), access.then_some(written));
        }
    }
}

/// The refresh goes on in a task of its own, after the request was answered from the cache.
#[tokio::test]
async fn an_event_of_a_background_refresh_names_the_request_that_caused_it() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let _capture = capture_application_log(&log);
    let f = fixture(vec![
        Reply::version(),
        ranking_reply(1),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
    ])
    .await;
    let mut config = single_account_config();
    config.response_cache = sirius_cache::Config::Memory {
        ttl_ms: 50,
        stale_while_revalidate_ms: 60_000,
        route_ttl_ms: BTreeMap::new(),
        max_entries: 8,
        max_bytes: 1 << 20,
        max_entry_bytes: 1 << 20,
    };
    let routes = service_routes(&api_region(&f, config));
    let access = AccessLog::new(access_log_config(root.path().join("access.log"))).unwrap();
    let app = served(Region::Jp, routes, Some(&access));
    let headers = [("authorization", "Bearer api")];
    let mut ids = Vec::new();
    for _ in 0..2 {
        let path = "/api/v1/songs/1/rankings";
        let (status, headers, _) = negotiated(&app, "GET", path, &headers).await;
        assert_eq!(status, 200);
        ids.push(headers["x-request-id"].to_str().unwrap().to_owned());
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    wait_for_events(&log, 1).await;
    let event = events(&log).remove(0);
    assert_eq!(event["error_code"], "MASTER_VERSION_MISMATCH");
    assert_eq!(event["request_id"], ids[1]);
    assert_eq!(event["route"], "/api/v1/songs/{song_id}/rankings");
}

#[tokio::test]
async fn a_login_is_logged_with_the_name_of_the_account_and_nothing_else_about_it() {
    let env = env(Region::Hk).await;
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let capture = capture_application_log(&log);
    let errors = &env.script.login_errors;
    errors.lock().unwrap().push_back((3, "SOME_REFUSAL"));
    let region = api_region(&env.f, env.cfg.clone());
    let app = served(Region::Hk, service_routes(&region), None);
    let path = "/internal/v1/account/player-data";
    assert_eq!(get_json(&app, path, "internal").await.0, 503);
    drop(capture);
    let text = std::fs::read_to_string(&log).unwrap();
    let events = events(&log);
    let failed: Vec<_> = events
        .iter()
        .filter(|e| e["account"] == "hk-guest")
        .collect();
    assert_eq!(failed.len(), 1, "{text}");
    assert_eq!(failed[0]["region"], "hk");
    assert_eq!(failed[0]["error_code"], "SOME_REFUSAL");
    assert_eq!(failed[0]["route"], path);
    for private in [UID, &env.script.player(), &env.script.credential(1)] {
        assert!(!text.contains(private), "{text}");
    }
}

/// The accounts are loaded on a thread of their own.
#[test]
fn an_event_of_an_account_reload_names_the_request_that_asked_for_it() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("application.log");
    let capture = capture_application_log(&log);
    let everywhere = tracing::dispatcher::get_default(Clone::clone);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || std::mem::forget(tracing::dispatcher::set_default(&everywhere)))
        .build()
        .unwrap();
    let path = "/internal/v1/accounts/reload";
    runtime.block_on(async {
        let mut env = env(Region::Hk).await;
        let state = root.path().join("sdk");
        env.cfg.global_login.as_mut().unwrap().state_directory = Some(state.clone());
        let region = api_region(&env.f, env.cfg.clone());
        let app = served(Region::Hk, service_routes(&region), None);
        // Another access key is another session, and the state file of this one is broken.
        let identity = env.cfg.accounts[0].global_identity_file.as_ref().unwrap();
        let mut document: Value =
            serde_json::from_slice(&std::fs::read(identity).unwrap()).unwrap();
        document["sdk"]["access_key"] = json!("another-key");
        write_private(identity, &document);
        let short = |text: &str| digest(text.as_bytes())[..16].to_owned();
        let session = short(&format!("{UID}\n{}", short("another-key")));
        write_private(
            &state.join(format!("sdk-session-{session}.json")),
            &json!({}),
        );
        let headers = [("authorization", "Bearer internal")];
        assert_eq!(negotiated(&app, "POST", path, &headers).await.0, 200);
    });
    drop(runtime);
    drop(capture);
    let events = events(&log);
    let ignored: Vec<_> = events
        .iter()
        .filter(|e| e["error_code"] == "sdk_session_state_ignored")
        .collect();
    assert_eq!(ignored.len(), 1, "{events:?}");
    assert_eq!(ignored[0]["region"], "hk");
    assert_eq!(ignored[0]["route"], path);
    let id = ignored[0]["request_id"].as_str().unwrap();
    uuid::Uuid::parse_str(id).unwrap();
}
