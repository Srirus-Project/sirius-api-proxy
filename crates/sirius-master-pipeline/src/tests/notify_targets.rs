//! Delivery of one update hint to all targets.

use crate::{
    fixtures::notification_policy,
    notify::{Error, Targets},
};
use axum::{
    http::{HeaderMap, StatusCode},
    Router,
};
use serde_json::{json, Value};
use sirius_core::{region::Region, scope::Scope};
use sirius_master::fixtures::registry_scope;
use sirius_testkit::{capture::logged, http::peer_http_server};
use std::{
    collections::BTreeMap,
    future::pending,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::Barrier;

const ACCEPTED: (StatusCode, &str) = (StatusCode::ACCEPTED, r#"{"status":"accepted"}"#);

/// The targets `names` in this order, all at `origin`. Each one's token is its name.
fn targets(origin: &str, names: &[&str], timeout: Duration) -> Targets {
    let mut policy = notification_policy(origin.into(), "SIRIUS_NOTIFY_TARGETS_UNUSED".into());
    let target = policy.targets.remove(0);
    let mut tokens = Vec::new();
    for name in names {
        let mut target = target.clone();
        target.name = (*name).into();
        policy.targets.push(target);
        tokens.push((*name).to_owned());
    }
    policy.request_timeout_ms = timeout.as_millis().try_into().unwrap();
    Targets::new(&policy, &tokens, registry_scope()).unwrap()
}
/// The target that a request is for.
fn called(headers: &HeaderMap) -> String {
    let token = headers["authorization"].to_str().unwrap();
    token.strip_prefix("Bearer ").unwrap().to_owned()
}
/// The document of a target that has accepted `hash`, or nothing yet.
fn accepted(name: &str, hash: Option<&str>) -> Value {
    json!({"name": name, "accepted_content_sha256": hash})
}

#[tokio::test]
async fn a_target_that_times_out_does_not_delay_the_others() {
    const TIMEOUT: Duration = Duration::from_secs(3);
    let names = ["stalled", "a", "b", "c", "d", "e", "f"];
    let stalls = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(Mutex::new(BTreeMap::<String, Vec<Instant>>::new()));
    let app = Router::new().fallback({
        let (stalls, calls) = (stalls.clone(), calls.clone());
        move |headers: HeaderMap| async move {
            let name = called(&headers);
            let stalled = name == "stalled" && stalls.load(Ordering::SeqCst);
            calls
                .lock()
                .unwrap()
                .entry(name)
                .or_default()
                .push(Instant::now());
            if stalled {
                pending::<()>().await;
            }
            ACCEPTED
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut targets = targets(&origin, &names, TIMEOUT);
    let hash = "a".repeat(64);
    let started = Instant::now();
    assert!(matches!(targets.deliver(&hash).await, Err(Error::Delivery)));
    assert!(
        started.elapsed() >= TIMEOUT,
        "the first target did not stall"
    );
    for name in &names[1..] {
        let received = calls.lock().unwrap()[*name][0] - started;
        assert!(received < TIMEOUT, "{name} after {received:?}");
    }
    // The order of the configuration stays, whoever answered first.
    let status = |targets: &Targets, stalled| {
        let mut expected = vec![accepted("stalled", stalled)];
        expected.extend(names[1..].iter().map(|name| accepted(name, Some(&hash))));
        assert_eq!(targets.status(), expected);
    };
    status(&targets, None);

    // The next pass asks only the one that has not accepted this content.
    stalls.store(false, Ordering::SeqCst);
    assert_eq!(targets.deliver(&hash).await.unwrap(), 1);
    status(&targets, Some(&hash));
    assert_eq!(targets.deliver(&hash).await.unwrap(), 0);
    let calls = calls.lock().unwrap();
    for name in names {
        assert_eq!(
            calls[name].len(),
            1 + usize::from(name == "stalled"),
            "{name}"
        );
    }
    server.abort();
}

#[tokio::test]
async fn four_targets_are_contacted_at_a_time() {
    let names: Vec<_> = (0..16).map(|number| format!("target-{number}")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let (active, most) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    // Nobody gets an answer before four are waiting for one, and then a fifth has time to come.
    let four = Arc::new(Barrier::new(4));
    let app = Router::new().fallback({
        let most = most.clone();
        move || async move {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            four.wait().await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            active.fetch_sub(1, Ordering::SeqCst);
            ACCEPTED
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut targets = targets(&origin, &names, Duration::from_secs(5));
    assert_eq!(targets.deliver(&"a".repeat(64)).await.unwrap(), 16);
    assert_eq!(most.load(Ordering::SeqCst), 4);
    server.abort();
}

#[tokio::test]
async fn a_cancelled_pass_keeps_what_was_accepted() {
    let answered = Arc::new(AtomicUsize::new(0));
    let app = Router::new().fallback({
        let answered = answered.clone();
        move |headers: HeaderMap| async move {
            if called(&headers) == "stalled" {
                pending::<()>().await;
            }
            answered.fetch_add(1, Ordering::SeqCst);
            ACCEPTED
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut targets = targets(&origin, &["stalled", "a", "b"], Duration::from_secs(30));
    let hash = "a".repeat(64);
    let pass = targets.deliver(&hash);
    assert!(tokio::time::timeout(Duration::from_secs(2), pass)
        .await
        .is_err());
    let expected = [
        accepted("stalled", None),
        accepted("a", Some(&hash)),
        accepted("b", Some(&hash)),
    ];
    assert_eq!(targets.status(), expected);
    assert_eq!(answered.load(Ordering::SeqCst), 2);
    server.abort();
}

/// The application log writes the field `target` and leaves unknown ones out.
#[tokio::test]
async fn a_refused_notice_names_its_target_in_the_log() {
    let app = Router::new().fallback(|headers: HeaderMap| async move {
        match called(&headers).as_str() {
            "refusing" => (StatusCode::SERVICE_UNAVAILABLE, "down"),
            _ => ACCEPTED,
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let mut targets = targets(&origin, &["accepting", "refusing"], Duration::from_secs(20));
    let hash = "a".repeat(64);
    let (delivery, lines) = logged(targets.deliver(&hash)).await;
    assert!(matches!(delivery, Err(Error::Delivery)));
    assert_eq!(
        lines,
        ["WARN sirius_master_pipeline::notify::targets: \
             Master notification was not accepted target=refusing"]
    );
    server.abort();
}

/// A registry announces what it serves, so it has no directory of snapshots to check.
#[test]
fn only_a_region_with_master_data_has_consumers() {
    let origin = "http://127.0.0.1:1".to_owned();
    let policy = notification_policy(origin, "SIRIUS_NOTIFY_TARGETS_UNUSED".into());
    for region in Region::ALL {
        let scope = Scope {
            region,
            ..registry_scope()
        };
        let accepted = policy.validate_policy(&scope).is_ok();
        assert_eq!(accepted, region != Region::Cn, "{}", region.name());
    }
}
