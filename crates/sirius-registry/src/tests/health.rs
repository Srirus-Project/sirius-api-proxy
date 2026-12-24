//! What a registry tells a monitoring system.

use super::support::{
    notification_policy, prepare_registry, registry_owner_config, standalone_registry_config,
};
use crate::{Config, Owner};
use axum::{response::IntoResponse, Router};
use serde_json::{json, Value};
use sirius_http::health::regions::{self, Access};
use sirius_master::fixtures::registry_fixture;
use sirius_testkit::http::{get_json, negotiated, peer_http_server};
use std::time::Duration;
use tokio::sync::watch;

const PATH: &str = "/health/regions";

fn shown_to(access: Access, mut cfg: Config) -> Config {
    cfg.region_health = Some(regions::Config { access });
    cfg
}
async fn document(app: &Router) -> Value {
    let (status, document) = get_json(app, PATH, "").await;
    assert_eq!(status, 200);
    document
}
async fn until(owner: &Owner, holds: impl Fn(&Value) -> bool) {
    let wait = async {
        while !holds(&owner.status()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), wait)
        .await
        .unwrap();
}
/// Every time is replaced by whether it is there.
fn timeless(mut region: Value) -> Value {
    fn known(at: &mut Value) {
        *at = at.is_string().into();
    }
    known(&mut region["last_success_at"]);
    for worker in region["workers"].as_object_mut().unwrap().values_mut() {
        known(&mut worker["last_success_at"]);
    }
    region
}

#[tokio::test]
async fn the_route_is_only_there_when_configured_and_takes_the_token_of_the_owner() {
    let owner = registry_owner_config("http://127.0.0.1:1".into(), "master".into());
    let app = prepare_registry(&owner).unwrap().router;
    assert_eq!(get_json(&app, "/health", "").await.0, 200);
    assert_eq!(negotiated(&app, "GET", PATH, &[]).await.0, 404);

    let everybody = shown_to(Access::Public, owner.clone());
    let app = prepare_registry(&everybody).unwrap().router;
    assert_eq!(get_json(&app, PATH, "").await.0, 200);
    let operators = shown_to(Access::Internal, owner);
    let app = prepare_registry(&operators).unwrap().router;
    for (token, expected) in [("", 401), ("registry-read", 401), ("registry-admin", 200)] {
        assert_eq!(get_json(&app, PATH, token).await.0, expected, "{token}");
    }

    let served = shown_to(
        Access::Internal,
        standalone_registry_config("master".into()),
    );
    let refused = prepare_registry(&served).err().unwrap();
    assert_eq!(
        refused.to_string(),
        "invalid configuration: region_health.access: is internal, which needs an owner: its token \
         opens the route"
    );
}

#[tokio::test]
async fn a_registry_without_an_owner_observes_nothing() {
    let mut cfg = shown_to(Access::Public, standalone_registry_config("master".into()));
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let app = prepare_registry(&cfg).unwrap().router;
    let quiet = json!({"state":"not_observed","reasons":[],"maintenance":false,
        "last_success_at":null,"workers":{}});
    assert_eq!(
        document(&app).await,
        json!({"status":"ok","regions":{"jp":quiet}})
    );
}

/// The source is away, and the snapshots that are there are published all the same.
#[tokio::test]
async fn the_synchronization_and_the_publication_fail_apart() {
    let away = Router::new()
        .fallback(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response() });
    let (origin, server) = peer_http_server(away).await;
    let (_root, _input, source, _) = registry_fixture();
    let cfg = registry_owner_config(origin.clone(), source.clone());
    let prepared = prepare_registry(&shown_to(Access::Public, cfg)).unwrap();
    let (app, owner) = (prepared.router, prepared.owner.unwrap());
    let jp = |document: Value| timeless(document["regions"]["jp"].clone());
    let before = jp(document(&app).await);
    assert_eq!(before["state"], "not_observed");
    assert_eq!(
        before["workers"]["master_sync"],
        json!({"consecutive_failures":0,"last_success_at":false})
    );

    let (shutdown, receiver) = watch::channel(false);
    let task = tokio::spawn(owner.clone().run(receiver));
    for failures in 1..=3 {
        if failures > 1 {
            owner.refresh();
        }
        until(&owner, |status| status["consecutive_failures"] == failures).await;
        let answer = document(&app).await;
        let (status, state, reasons) = match failures {
            3 => ("degraded", "degraded", json!(["master_sync_failing"])),
            _ => ("ok", "ok", json!([])),
        };
        assert_eq!(answer["status"], status);
        assert_eq!(
            jp(answer.clone()),
            json!({
                "state": state,
                "reasons": reasons,
                "maintenance": false,
                "last_success_at": true,
                "workers": {
                    "master_sync":
                        {"consecutive_failures": failures, "last_success_at": false},
                    "master_publication": {"consecutive_failures": 0, "last_success_at": true},
                },
            })
        );
        let text = answer.to_string();
        assert!(!text.contains(&origin) && !text.contains("master-fixture"));
    }

    // What is installed is broken now. A pass for a local publication does not ask the source.
    let pointer = std::fs::read_to_string(source.join("CURRENT")).unwrap();
    std::fs::write(source.join(pointer).join("MasterFixture.json"), b"{}").unwrap();
    for failures in 1..=3 {
        owner.publish_local();
        let failed = |status: &Value| status["publication"]["consecutive_failures"] == failures;
        until(&owner, failed).await;
    }
    let answer = jp(document(&app).await);
    assert_eq!(
        answer["reasons"],
        json!(["master_sync_failing", "master_publication_failing"])
    );
    let workers = &answer["workers"];
    assert_eq!(workers["master_sync"]["consecutive_failures"], 3);
    assert_eq!(workers["master_publication"]["consecutive_failures"], 3);
    assert_eq!(answer["last_success_at"], true);
    shutdown.send(true).unwrap();
    task.await.unwrap();
    server.abort();
}
