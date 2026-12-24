//! Account administration while accounts or the path fail.

use crate::{
    api,
    client::{GameClient, VERSION},
    error::AppError,
    tests::support::{
        body, client, empty_profile_reply, fixture, master_version_reply, pool_config,
        profile_call, region_around, sent, sent_versions, signal_reply, single_account_config,
        Reply,
    },
};
use hyper::Request;
use serde_json::{json, Value};
use std::time::Duration;
use tower::ServiceExt;

#[tokio::test]
async fn pool_disables_failed_auth_without_replaying_request_or_changing_private_identity() {
    let mut denied = empty_profile_reply();
    denied.trailers.insert("grpc-status", "16".parse().unwrap());
    let f = fixture(vec![Reply::version(), denied, empty_profile_reply()]).await;
    let c = client(&f, pool_config());
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2); // no failover retry
    assert_eq!(c.account_status().unwrap()["accounts"][0]["disabled"], true);
    assert!(matches!(
        c.call(crate::client::WHOAMI, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    c.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
        .await
        .unwrap();
    assert_eq!(f.received.lock().unwrap()[2].1["x-player-id"], "player-two");
    assert!(matches!(
        c.call_account("missing", crate::client::WHOAMI).await,
        Err(AppError::NotFound)
    ));
    let app = api::router(
        region_around(&pool_config(), c),
        "public".into(),
        "private".into(),
    );
    for (path, method, token, expected) in [
        ("/internal/v1/accounts", "GET", "public", 401),
        ("/internal/v1/accounts/reload", "POST", "public", 401),
        (
            "/internal/v1/accounts/one/player-data",
            "GET",
            "public",
            401,
        ),
        ("/internal/v1/accounts", "GET", "private", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}

/// An application log file subscriber made the thread default for the returned guard.
fn capture_application_log(
    path: &std::path::Path,
) -> (
    tracing::subscriber::DefaultGuard,
    tracing_appender::non_blocking::WorkerGuard,
    tracing::Dispatch,
) {
    let config = crate::application_log::Config {
        level: crate::application_log::Level::Info,
        format: crate::access_log::Format::Json,
        output: crate::access_log::Output::File {
            path: path.to_path_buf(),
            rotation: crate::access_log::Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 128,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    // A second live dispatcher keeps callsite interest from being cached by parallel tests.
    let second = tracing::Dispatch::new(tracing_subscriber::registry());
    (tracing::subscriber::set_default(subscriber), guard, second)
}

#[tokio::test]
async fn path_faults_from_two_accounts_open_the_path_and_leave_accounts_healthy() {
    let directory = tempfile::tempdir().unwrap();
    let log = directory.path().join("application.log");
    let (default, guard, second) = capture_application_log(&log);
    let mut cfg = pool_config();
    cfg.account_pool.failure_threshold = 2;
    cfg.account_pool.cooldown_seconds = 1;
    let mut slow = empty_profile_reply();
    slow.delay = Duration::from_millis(500);
    let f = fixture(vec![
        Reply::version(),
        slow.clone(),
        slow,
        empty_profile_reply(),
    ])
    .await;
    let mut c = client(&f, cfg.clone());
    GameClient::set_test_timeout(&mut c, Duration::from_millis(100));
    c.call(VERSION, json!({})).await.unwrap();
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    assert!(matches!(profile().await, Err(AppError::Timeout)));
    // A single account's timeout is still charged to it.
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert_eq!(status["path"]["state"], "closed");
    assert_eq!(status["path"]["attributed"], false);
    assert!(matches!(profile().await, Err(AppError::Timeout)));
    // The second account's timeout makes it the path's: both accounts stay healthy.
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["consecutive_failures"], 0);
        assert_eq!(account["cooldown_remaining_seconds"], 0);
    }
    assert_eq!(status["path"]["state"], "open");
    assert_eq!(status["path"]["failures"], 2);
    assert_eq!(status["path"]["attributed"], true);
    assert!(status.get("sdk_path").is_none());
    // New calls are refused before any upstream contact.
    assert!(matches!(
        profile().await,
        Err(AppError::UpstreamUnavailable)
    ));
    assert_eq!(f.received.lock().unwrap().len(), 3);
    let app = api::router(
        region_around(&cfg, c.clone()),
        "api".into(),
        "internal".into(),
    );
    let get = |path: &'static str, token: &'static str| {
        app.clone().oneshot(
            Request::get(path)
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    let response = get("/api/v1/system", "api").await.unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(
        body(response).await,
        json!({"error":"game upstream is temporarily unreachable","code":"upstream_unavailable"})
    );
    let response = get("/internal/v1/accounts", "internal").await.unwrap();
    assert_eq!(response.status(), 200);
    let accounts = body(response).await;
    let path = accounts["path"].as_object().unwrap();
    assert_eq!(
        path.keys().collect::<Vec<_>>(),
        ["attributed", "cooldown_remaining_ms", "failures", "state"]
    );
    assert!(!accounts.to_string().contains("player-"));
    assert!(!accounts.to_string().contains("secret-"));
    assert_eq!(f.received.lock().unwrap().len(), 3);
    // After the probe interval one call goes out; its answer closes the path.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    profile().await.unwrap();
    assert_eq!(f.received.lock().unwrap().len(), 4);
    assert_eq!(c.account_status().unwrap()["path"]["state"], "closed");
    drop((default, second));
    drop(guard);
    let text = std::fs::read_to_string(&log).unwrap();
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let opened = rows
        .iter()
        .find(|row| row["fields"]["event"] == "upstream_path_opened")
        .expect("opened event");
    assert_eq!(opened["level"], "WARN");
    assert_eq!(opened["fields"]["region"], "jp");
    assert_eq!(opened["fields"]["error_code"], "upstream_timeout");
    assert_eq!(opened["fields"]["cooldown_ms"], 1000);
    assert!(rows
        .iter()
        .any(|row| row["fields"]["event"] == "upstream_path_recovered"));
    assert!(!text.contains("\"one\"") && !text.contains("\"two\""));
    assert!(!text.contains("player-") && !text.contains("secret-"));
}

#[tokio::test]
async fn mismatch_with_grpc_16_and_7_keeps_jp_account_enabled_and_refreshes_first() {
    use crate::client::PROFILE;
    for status in ["16", "7"] {
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("application.log");
        let (default, guard, second) = capture_application_log(&log);
        let f = fixture(vec![
            master_version_reply("v1"),
            signal_reply(status, "MASTER_VERSION_MISMATCH"),
            master_version_reply("v2"),
            empty_profile_reply(),
        ])
        .await;
        let cfg = single_account_config();
        let c = client(&f, cfg.clone());
        c.call(VERSION, json!({})).await.unwrap();
        let app = api::router(
            region_around(&cfg, c.clone()),
            "api".into(),
            "internal".into(),
        );
        let get = |path: &'static str, token: &'static str| {
            app.clone().oneshot(
                Request::get(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
        };
        // The call that received the signal fails as before and is not replayed.
        let response = get("/api/v1/players/by-profile-id/1", "api").await.unwrap();
        assert_eq!(response.status(), 502);
        let value = body(response).await;
        assert_eq!(value["code"], "upstream_grpc");
        assert_eq!(value["grpc_status"], status.parse::<u16>().unwrap());
        assert!(!value.to_string().contains("SECRET"));
        assert_eq!(f.received.lock().unwrap().len(), 2);
        let accounts = body(get("/internal/v1/accounts", "internal").await.unwrap()).await;
        assert_eq!(accounts["accounts"][0]["disabled"], false, "{status}");
        assert_eq!(accounts["accounts"][0]["consecutive_failures"], 0);
        assert!(c.version_state_for_test().await.1);
        // The next call refreshes first, without the rejected header.
        profile_call(&c).await.unwrap();
        assert_eq!(
            sent_versions(&f)[2..],
            [sent(VERSION, None), sent(PROFILE, Some("v2"))]
        );
        assert!(!c.version_state_for_test().await.1);
        drop((default, second));
        drop(guard);
        let text = std::fs::read_to_string(&log).unwrap();
        let row = text
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|row| row["fields"]["error_code"] == "MASTER_VERSION_MISMATCH")
            .expect("mismatch logged");
        assert_eq!(row["level"], "WARN");
        assert_eq!(row["fields"]["region"], "jp");
        assert_eq!(row["fields"]["status"], status.parse::<u16>().unwrap());
        assert!(!text.contains("SECRET") && !text.contains("secret-one"));
    }
}
