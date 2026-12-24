//! Administration of the delivery ledger without a worker.

use crate::tests::support::archive_dispatch_identity;
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use sirius_dispatch::failure::FailureCode;
use tower::ServiceExt;

#[tokio::test]
async fn asset_dispatch_admin_pages_and_adopts_with_auth_and_durable_transitions() {
    use crate::{
        asset_outbox::{Identity, Outbox},
        region::Region,
    };
    use sirius_dispatch::jobs::{Operation, Request as JobRequest};
    let dir = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(dir.path(), 10).unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: JobRequest {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity.clone()).unwrap();
    store.begin_send(&key).unwrap();
    store.fail(&key, FailureCode::SubmissionAmbiguous).unwrap();
    let mut other = identity;
    other.resource_version = "2".into();
    let pending = store.observe(other).unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 10),
    );
    let owner = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            crate::asset_dispatch_admin::handle(command, &mut store);
        }
        store
    });
    let app = crate::asset_dispatch_admin::router(
        control,
        "/internal/v1/jp/asset-dispatch",
        "admin".into(),
    );
    let base = "/internal/v1/jp/asset-dispatch/entries";
    let get = |url: &str, token: &str| {
        Request::get(url)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(get(base, "public"))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&format!("{base}?limit=0"), "admin"))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        app.clone()
            .oneshot(get(&format!("{base}?after=invalid"), "admin"))
            .await
            .unwrap()
            .status(),
        400
    );
    let response = app
        .clone()
        .oneshot(get(&format!("{base}?limit=1"), "admin"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let page: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(page["total"], 2);
    let next = page["next_after"].as_str().unwrap();
    let response = app
        .clone()
        .oneshot(get(&format!("{base}?limit=1&after={next}"), "admin"))
        .await
        .unwrap();
    let second: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(second["next_after"].is_null());
    assert_ne!(page["entries"][0]["key"], second["entries"][0]["key"]);
    let post = |key: &str, token: &str, body: Value| {
        Request::post(format!("{base}/{key}/adopt"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    };
    let id = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "public", json!({"job_id":id})))
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "admin", json!({"job_id":"invalid"})))
            .await
            .unwrap()
            .status(),
        400
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&key, "admin", json!({"job_id":id,"submit":true})))
            .await
            .unwrap()
            .status(),
        422
    );
    assert_eq!(
        app.clone()
            .oneshot(post(&pending, "admin", json!({"job_id":id})))
            .await
            .unwrap()
            .status(),
        409
    );
    for _ in 0..2 {
        assert_eq!(
            app.clone()
                .oneshot(post(&key, "admin", json!({"job_id":id})))
                .await
                .unwrap()
                .status(),
            200
        );
    }
    assert_eq!(
        app.clone()
            .oneshot(post(
                &key,
                "admin",
                json!({"job_id":uuid::Uuid::new_v4().to_string()})
            ))
            .await
            .unwrap()
            .status(),
        409
    );
    drop(app);
    let store = owner.await.unwrap();
    assert!(
        matches!(&store.entries()[&key].state, crate::asset_outbox::State::Submitted { job_id } if job_id == &id)
    );
    drop(store);
    let reopened = Outbox::open(dir.path(), 10).unwrap();
    assert!(
        matches!(&reopened.entries()[&key].state, crate::asset_outbox::State::Submitted { job_id } if job_id == &id)
    );
}

#[tokio::test]
async fn asset_dispatch_admin_abandoned_commands_do_not_mutate_after_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = crate::asset_outbox::Outbox::open(dir.path(), 1).unwrap();
    let identity = crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: sirius_dispatch::jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: sirius_dispatch::jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity).unwrap();
    store.begin_send(&key).unwrap();
    store.fail(&key, FailureCode::SubmissionAmbiguous).unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 1),
    );
    let app = crate::asset_dispatch_admin::router(control, "/dispatch", "admin".into());
    let request = Request::post(format!("/dispatch/entries/{key}/adopt"))
        .header("authorization", "Bearer admin")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::to_vec(&json!({"job_id":uuid::Uuid::new_v4().to_string()})).unwrap(),
        ))
        .unwrap();
    // Simulate a reconciliation pass that outlasts the HTTP control deadline.
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 503);
    crate::asset_dispatch_admin::handle(commands.recv().await.unwrap(), &mut store);
    assert!(matches!(
        store.entries()[&key].state,
        crate::asset_outbox::State::Failed { .. }
    ));
    drop(commands);
    let response = app
        .oneshot(
            Request::get("/dispatch/entries")
                .header("authorization", "Bearer admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
}

#[tokio::test]
async fn dispatch_archive_admin_requires_auth_completion_and_survives_owner_restart() {
    use crate::asset_outbox::Outbox;
    let root = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(root.path(), 2).unwrap();
    let identity = archive_dispatch_identity("v1");
    let key = store.observe(identity.clone()).unwrap();
    let job = uuid::Uuid::new_v4().to_string();
    store.begin_send(&key).unwrap();
    store.acknowledge(&key, &job).unwrap();
    store.complete(&key, &job, &"b".repeat(64), None).unwrap();
    let pending = store.observe(archive_dispatch_identity("v2")).unwrap();
    let (control, mut commands, _) = crate::asset_dispatch_admin::channel(
        crate::asset_dispatch_admin::DispatchStatus::pending(&store, 2),
    );
    let owner = tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            crate::asset_dispatch_admin::handle(command, &mut store);
        }
        store
    });
    let app = crate::asset_dispatch_admin::router(
        control,
        "/internal/v1/jp/asset-dispatch",
        "admin".into(),
    );
    let base = "/internal/v1/jp/asset-dispatch/entries";
    let post = |key: &str, token: &str, id: &str| {
        Request::post(format!("{base}/{key}/archive"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({"job_id":id}).to_string()))
            .unwrap()
    };
    for (selected, token, id, status) in [
        (&key, "public", job.as_str(), 401),
        (&pending, "admin", job.as_str(), 409),
        (&key, "admin", "bad", 400),
        (&key, "admin", job.as_str(), 200),
        (&key, "admin", job.as_str(), 200),
    ] {
        assert_eq!(
            app.clone()
                .oneshot(post(selected, token, id))
                .await
                .unwrap()
                .status(),
            status
        );
    }
    let request = Request::get(format!("{base}/{key}"))
        .header("authorization", "Bearer admin")
        .body(axum::body::Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    let value: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(value["archived"], true);
    assert_eq!(value["entry"]["state"]["job_id"], job);
    drop(app);
    let store = owner.await.unwrap();
    assert_eq!(store.entries().len(), 1);
    drop(store);
    let mut store = Outbox::open(root.path(), 2).unwrap();
    assert_eq!(store.observe(identity).unwrap(), key);
    assert_eq!(store.entries().len(), 1);
}
