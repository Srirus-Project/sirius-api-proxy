//! Resubmission rules of the worker.

use crate::tests::support::{client, config, fixture, peer_http_server};
use serde_json::{json, Value};
use sirius_testkit::updater::Updater;

/// Runs `rounds` reconciliations against an updater whose POSTs answer `statuses` in order
/// (202 accepts). Returns the entry's final state, the POST count and the distinct keys sent.
async fn dispatch_submissions(statuses: Vec<u16>, rounds: usize) -> (Value, usize, usize) {
    use crate::asset_dispatch::{Config as DispatchConfig, Target, Worker};
    let updater = Updater::answering(statuses);
    let (origin, server) = peer_http_server(updater.router()).await;
    let directory = tempfile::tempdir().unwrap();
    let game = fixture(vec![]).await;
    let mut cfg = config();
    let token = format!("SIRIUS_DISPATCH_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token, "dispatch-only-token");
    cfg.asset_dispatch = Some(DispatchConfig {
        state_directory: directory.path().join("outbox"),
        interval_seconds: 10,
        request_timeout_ms: 1000,
        history_capacity: 100,
        targets: vec![Target {
            user_agent: None,
            origin,
            token_env: token,
            allow_http: true,
            profile: "full".into(),
            profile_revision: "1".into(),
            require_full_catalog: true,
            require_full_export: true,
            require_publication: false,
        }],
    });
    let mut worker = Worker::new(&cfg, client(&game, cfg.clone())).unwrap();
    worker
        .observe(&crate::resources::ResourceSnapshot {
            schema_version: 2,
            region: crate::region::Region::Jp,
            environment: "release".into(),
            platform: "iOS",
            client_version: "1.0.3".into(),
            protocol_version: "1.0.3".into(),
            master_version: None,
            resource_version: "r1".into(),
            platform_hash: "hash1".into(),
            effective_cdn_root: String::new(),
            credential_ref: String::new(),
            observed_at: chrono::Utc::now(),
            source: "remote",
            catalog_layout: None,
            catalog_url: None,
            bundle_base_url: None,
            cdn_authorization: None,
        })
        .unwrap();
    for _ in 0..rounds {
        worker.reconcile().await.unwrap();
    }
    drop(worker);
    server.abort();
    let ledger: Value = serde_json::from_slice(
        &std::fs::read(directory.path().join("outbox/outbox.json")).unwrap(),
    )
    .unwrap();
    let state = ledger["entries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["state"]
        .clone();
    if state["state"] == "failed" {
        let key = ledger["entries"]
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let mut outbox =
            crate::asset_outbox::Outbox::open(&directory.path().join("outbox"), 100).unwrap();
        let adoptable = outbox
            .adopt(&key, &uuid::Uuid::new_v4().to_string())
            .is_ok();
        assert_eq!(adoptable, state["code"] == "submission_ambiguous");
    }
    let sent = updater.submissions();
    let keys: std::collections::HashSet<_> = sent.iter().collect();
    (state, sent.len(), keys.len())
}

#[tokio::test]
async fn asset_dispatch_resubmits_busy_refusals_and_fails_definite_rejections() {
    // Busy answers are resubmitted with the same Idempotency-Key until accepted.
    let (state, posts, keys) = dispatch_submissions(vec![429, 503, 202], 3).await;
    assert_eq!(state["state"], "submitted");
    assert_eq!((posts, keys), (3, 1));
    // ... but only a bounded number of times.
    let (state, posts, _) = dispatch_submissions(vec![503; 12], 12).await;
    assert_eq!(
        state,
        json!({"state":"failed","job_id":null,"code":"submission_refused"})
    );
    assert_eq!(posts, 10);
    // A definite rejection is terminal after one POST and is not adoptable.
    for (status, code) in [
        (400, "submission_rejected"),
        (422, "submission_rejected"),
        (401, "submission_unauthorized"),
        (403, "submission_unauthorized"),
        (409, "idempotency_conflict"),
    ] {
        let (state, posts, _) = dispatch_submissions(vec![status], 2).await;
        assert_eq!(state["code"], code, "{status}");
        assert_eq!(posts, 1, "{status}");
    }
    // Other failures may have been accepted: never replayed, left for the operator.
    let (state, posts, _) = dispatch_submissions(vec![502], 2).await;
    assert_eq!(state["code"], "submission_ambiguous");
    assert_eq!(posts, 1);
}
