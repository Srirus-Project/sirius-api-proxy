//! Refresh of the Master version and reactions to version signals.

use crate::{
    client::{GameClient, VERSION},
    error::AppError,
    tests::support::{
        client, config, copy_protocol_bundle, edit_version_proto, empty_profile_reply, fixture,
        grpc_reply, master_version_reply, pool_config, profile_call, sent, sent_versions,
        signal_reply, single_account_config, unavailable_reply, wait_for_requests, whoami_reply,
        Reply,
    },
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn stale_version_refreshes_before_the_call_and_fresh_version_does_not() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        empty_profile_reply(),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    profile_call(&c).await.unwrap();
    profile_call(&c).await.unwrap();
    let (remaining, suspect, backoff) = c.version_state_for_test().await;
    assert!(remaining.unwrap() > Duration::from_secs(590));
    assert!(!suspect && !backoff);
    c.age_version_for_test(Duration::from_secs(601)).await;
    profile_call(&c).await.unwrap();
    // The age refresh keeps the steady-state Version shape, current header included.
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
    assert!(c.version_state_for_test().await.0.unwrap() > Duration::from_secs(590));
}

#[tokio::test]
async fn client_update_required_keeps_account_and_does_not_refresh() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    assert!(matches!(profile_call(&c).await, Err(AppError::Grpc(16))));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    assert!(!c.version_state_for_test().await.1);
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
        ]
    );
}

#[tokio::test]
async fn jp_player_data_whoami_mismatch_does_not_disable_the_account() {
    use crate::client::{PLAYER_DATA, WHOAMI};
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        master_version_reply("v2"),
        whoami_reply("player-one"),
    ])
    .await;
    let c = client(&f, single_account_config());
    assert!(matches!(
        c.call_account("one", PLAYER_DATA).await,
        Err(AppError::Grpc(16))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    c.call_account("one", WHOAMI).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(WHOAMI, Some("v1")),
            sent(VERSION, None),
            sent(WHOAMI, Some("v2")),
        ]
    );
    // A plain 16 on the identity check still disables, as before.
    let f = fixture(vec![Reply::version(), grpc_reply("16")]).await;
    let c = client(&f, single_account_config());
    assert!(c.call_account("one", PLAYER_DATA).await.is_err());
    assert_eq!(c.account_status().unwrap()["accounts"][0]["disabled"], true);
}

#[tokio::test]
async fn concurrent_suspect_calls_refresh_once() {
    use crate::client::PROFILE;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut refreshed = master_version_reply("v2");
    refreshed.gate = Some(gate.clone());
    let mut replies = vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        refreshed,
    ];
    replies.extend(std::iter::repeat_n(empty_profile_reply(), 20));
    let f = fixture(replies).await;
    let c = client(&f, pool_config());
    assert!(profile_call(&c).await.is_err());
    let calls = (0..20)
        .map(|_| {
            let c = c.clone();
            tokio::spawn(async move { profile_call(&c).await })
        })
        .collect::<Vec<_>>();
    wait_for_requests(&f, 3).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Everyone waits for the refresh instead of repeating the rejected header.
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    for call in calls {
        call.await.unwrap().unwrap();
    }
    let seen = sent_versions(&f);
    assert_eq!(seen.iter().filter(|(route, _)| route == VERSION).count(), 2);
    assert_eq!(seen[2], sent(VERSION, None));
    assert!(seen[3..].iter().all(|s| *s == sent(PROFILE, Some("v2"))));
    let status = c.account_status().unwrap();
    for account in status["accounts"].as_array().unwrap() {
        assert_eq!(account["disabled"], false);
    }
}

#[tokio::test]
async fn concurrent_age_refresh_does_not_block_callers() {
    use crate::client::PROFILE;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut refreshed = master_version_reply("v2");
    refreshed.gate = Some(gate.clone());
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        refreshed,
        empty_profile_reply(),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, pool_config());
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    let refreshing = {
        let c = c.clone();
        tokio::spawn(async move { profile_call(&c).await })
    };
    wait_for_requests(&f, 3).await;
    // Another caller does not wait for an age-only refresh: it keeps the current header.
    tokio::time::timeout(Duration::from_secs(2), profile_call(&c))
        .await
        .unwrap()
        .unwrap();
    assert!(!refreshing.is_finished());
    gate.add_permits(1);
    refreshing.await.unwrap().unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
}

#[tokio::test]
async fn failed_refresh_keeps_old_header_and_backs_off() {
    use crate::client::PROFILE;
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        unavailable_reply(),
        empty_profile_reply(),
        empty_profile_reply(),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, single_account_config());
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    profile_call(&c).await.unwrap();
    let (_, suspect, backoff) = c.version_state_for_test().await;
    assert!(!suspect && backoff);
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    assert_eq!(status["accounts"][0]["cooldown_remaining_seconds"], 0);
    // Inside the retry window the old header is used without another Version.
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(31)).await;
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f),
        [
            sent(VERSION, None),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(PROFILE, Some("v1")),
            sent(VERSION, Some("v1")),
            sent(PROFILE, Some("v2")),
        ]
    );
    assert!(!c.version_state_for_test().await.2);
}

#[tokio::test]
async fn refresh_uses_at_most_half_the_remaining_deadline() {
    let mut slow = master_version_reply("v2");
    slow.delay = Duration::from_secs(2);
    let f = fixture(vec![
        master_version_reply("v1"),
        empty_profile_reply(),
        slow,
        empty_profile_reply(),
    ])
    .await;
    let mut c = client(&f, single_account_config());
    GameClient::set_test_timeout(&mut c, Duration::from_secs(1));
    profile_call(&c).await.unwrap();
    c.age_version_for_test(Duration::from_secs(601)).await;
    let started = tokio::time::Instant::now();
    profile_call(&c).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(1));
    let seen = f.received.lock().unwrap();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[3].1["x-master-version"], "v1");
    let budget: u64 = seen[3].1["grpc-timeout"]
        .to_str()
        .unwrap()
        .strip_suffix('m')
        .unwrap()
        .parse()
        .unwrap();
    assert!(budget <= 500, "{budget}");
}

#[tokio::test]
async fn bootstrap_without_version_still_fails_closed() {
    let f = fixture(vec![unavailable_reply()]).await;
    let c = client(&f, single_account_config());
    assert!(matches!(profile_call(&c).await, Err(AppError::Grpc(14))));
    assert_eq!(f.received.lock().unwrap().len(), 1);
    assert_eq!(c.version_state_for_test().await, (None, false, false));
}

#[tokio::test]
async fn late_mismatch_for_replaced_version_is_ignored() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut late = signal_reply("16", "MASTER_VERSION_MISMATCH");
    late.gate = Some(gate.clone());
    let f = fixture(vec![
        master_version_reply("v1"),
        late,
        master_version_reply("v2"),
    ])
    .await;
    let c = client(&f, single_account_config());
    c.call(VERSION, json!({})).await.unwrap();
    let pending = {
        let c = c.clone();
        tokio::spawn(async move { profile_call(&c).await })
    };
    wait_for_requests(&f, 2).await;
    c.call(VERSION, json!({})).await.unwrap();
    gate.add_permits(1);
    assert!(matches!(pending.await.unwrap(), Err(AppError::Grpc(16))));
    assert!(!c.version_state_for_test().await.1);
    assert_eq!(c.observation().await.master_version.as_deref(), Some("v2"));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
}

#[tokio::test]
async fn mismatch_with_status_14_is_not_retried_anonymously() {
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("14", "MASTER_VERSION_MISMATCH"),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream.anonymous_attempts = 3;
    cfg.upstream.retry_delay_ms = 1;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(crate::client::ANNOUNCEMENTS, json!({"selectedTab":0}))
            .await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2);
    assert!(c.version_state_for_test().await.1);
    // An application code on 14 is an answer, not a path fault.
    assert_eq!(c.account_status().unwrap()["path"]["failures"], 0);
}

#[tokio::test]
async fn protocol_reload_resets_version_freshness() {
    use crate::client::PROFILE;
    let directory = copy_protocol_bundle();
    let mut cfg = single_account_config();
    cfg.protocol_directory = directory.path().into();
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        master_version_reply("v2"),
        empty_profile_reply(),
    ])
    .await;
    let c = client(&f, cfg);
    assert!(profile_call(&c).await.is_err());
    assert!(c.version_state_for_test().await.1);
    edit_version_proto(
        directory.path(),
        "string version = 1;",
        "string version = 1;\n  string extra = 2;",
    );
    std::fs::write(
        directory.path().join("bundle.json"),
        r#"{"version":"1.0.4"}"#,
    )
    .unwrap();
    c.reload_protocol().await.unwrap();
    assert_eq!(c.version_state_for_test().await, (None, false, false));
    profile_call(&c).await.unwrap();
    assert_eq!(
        sent_versions(&f)[2..],
        [sent(VERSION, None), sent(PROFILE, Some("v2"))]
    );
}
