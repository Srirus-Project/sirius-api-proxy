//! What a region says about itself, from every part that it has.

use super::support::{
    api_region, config, fixture, idle_client, maintenance_reply, pool_config, signal_reply, Reply,
};
use crate::{fixtures::ServedRegion, Settings};
use serde_json::{json, Value};
use sirius_core::rpc::VERSION;
use sirius_dispatch::{
    control::{channel, Control, DispatchStatus, Progress},
    outbox::Outbox,
};
use sirius_http::health::regions;
use sirius_internal::health::{Probe, Probes};
use sirius_master::admission::Gate;
use sirius_master_pipeline::{fixtures::report_update, hub::Workers, status::Tally};
use sirius_testkit::http::get_json;
use std::sync::Arc;

const NOON: &str = "2026-12-25T12:00:00Z";

/// The answer for a service that has only this region.
async fn shown(region: &ServedRegion, dispatcher: Option<&Control>) -> Value {
    let health = region.state.health(dispatcher).await;
    let probe: Probe = Arc::new(move || {
        let health = health.clone();
        Box::pin(async move { health })
    });
    let probes = Probes::from_iter([("jp", probe)]);
    let app = regions::router(move || probes.clone().document(), None);
    let (status, document) = get_json(&app, "/health/regions", "").await;
    assert_eq!(status, 200);
    document["regions"]["jp"].clone()
}
/// JP with these Master workers and without a game.
fn with_workers(workers: Workers) -> ServedRegion {
    let settings = Settings {
        scope: config().scope(),
        routing: None,
        client_auth: None,
        master_directory: None,
        master_database: None,
    };
    let client = idle_client(&config());
    ServedRegion::new(settings, workers, client, Gate::tables()).unwrap()
}

#[tokio::test]
async fn a_region_that_the_game_refuses_recovers_with_the_next_success() {
    let f = fixture(vec![
        Reply::version(),
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        maintenance_reply("2"),
        Reply::version(),
    ])
    .await;
    let region = api_region(&f, pool_config());
    let before = shown(&region, None).await;
    let quiet = json!({"state":"not_observed","reasons":[],"maintenance":false,
        "last_success_at":null,"workers":{}});
    assert_eq!(before, quiet);
    let mut succeeded = Value::Null;
    for (state, reasons, maintenance) in [
        ("ok", json!([]), false),
        ("degraded", json!(["client_update_required"]), false),
        // The version is still refused as far as anybody knows.
        ("degraded", json!(["client_update_required"]), true),
        ("ok", json!([]), false),
    ] {
        let _ = region.client.call(VERSION, json!({})).await;
        let now = shown(&region, None).await;
        assert_eq!(now["state"], state);
        assert_eq!(now["reasons"], reasons);
        assert_eq!(now["maintenance"], maintenance);
        assert!(now["last_success_at"].is_string());
        // A failure hides nothing of the last success.
        if state == "degraded" {
            assert_eq!(now["last_success_at"], succeeded);
        }
        succeeded = now["last_success_at"].clone();
    }
}

#[tokio::test]
async fn a_maintenance_alone_is_no_reason() {
    let f = fixture(vec![maintenance_reply("14")]).await;
    let region = api_region(&f, pool_config());
    let _ = region.client.call(VERSION, json!({})).await;
    assert_eq!(
        shown(&region, None).await,
        json!({"state":"ok","reasons":[],"maintenance":true,"last_success_at":null,"workers":{}})
    );
}

#[tokio::test]
async fn the_worker_that_installs_snapshots_is_named_with_its_failures() {
    let none = Workers::default();
    let update = Workers {
        update: true,
        ..none
    };
    let sync = Workers { sync: true, ..none };
    for (workers, name, reason) in [
        (update, "master_update", "master_update_failing"),
        (sync, "master_sync", "master_sync_failing"),
    ] {
        let region = with_workers(workers);
        for (failures, reasons) in [(2, json!([])), (3, json!([reason])), (0, json!([]))] {
            let tally = Tally {
                consecutive_failures: failures,
                last_success_at: Some(NOON.parse().unwrap()),
            };
            report_update(&region.hub, tally);
            let now = shown(&region, None).await;
            assert_eq!(now["reasons"], reasons, "{name} {failures}");
            let passes = json!({"consecutive_failures":failures,"last_success_at":NOON});
            assert_eq!(now["workers"], json!({ name: passes }));
        }
    }
    let all = Workers {
        update: true,
        git: true,
        database: true,
        ..none
    };
    let workers = shown(&with_workers(all), None).await["workers"].take();
    let names = Vec::from_iter(workers.as_object().unwrap().keys().cloned());
    assert_eq!(names, ["master_database", "master_git", "master_update"]);
}

/// The states of the dispatcher that end by themselves, and those that do not.
#[tokio::test]
async fn a_dispatcher_fails_with_its_cycles_its_newest_delivery_or_itself() {
    let directory = tempfile::tempdir().unwrap();
    let store = Outbox::open(directory.path(), 10).unwrap();
    let region = with_workers(Workers::default());
    let succeeded = Some(NOON.parse().unwrap());
    for (consecutive_failures, given_up, stopped, degraded) in [
        (0, 0, None, false),
        (2, 0, None, false),
        (3, 0, None, true),
        (0, 1, None, true),
        (0, 0, Some("asset_outbox_storage"), true),
        (0, 0, Some("shutdown"), false),
    ] {
        let status = DispatchStatus {
            status: if stopped.is_some() { "stopped" } else { "idle" },
            stop_reason: stopped,
            progress: Progress {
                consecutive_failures,
                last_success_at: succeeded,
                given_up,
            },
            ..DispatchStatus::pending(&store, 10)
        };
        let (control, _commands, _publisher) = channel(status);
        let now = shown(&region, Some(&control)).await;
        let reasons = if degraded {
            json!(["asset_dispatch_failing"])
        } else {
            json!([])
        };
        assert_eq!(now["reasons"], reasons);
        let passes = json!({"consecutive_failures":consecutive_failures,"last_success_at":NOON});
        assert_eq!(now["workers"], json!({ "asset_dispatch": passes }));
    }
}
