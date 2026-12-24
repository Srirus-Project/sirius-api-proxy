//! The events of a client. Alerts select them by target, message and `error_code`, so a change of
//! an expected line is a change for whoever runs the service.

use crate::{
    tests::support::{
        client, empty_profile_reply, fixture, global, master_version_reply, profile_call,
        sdk::identity_file, signal_reply, single_account_config, unavailable_reply,
    },
    GameClient,
};
use serde_json::json;
use sirius_core::{region::Region, rpc::PLAYER_DATA};
use sirius_testkit::capture::Capture;
use std::{future::Future, time::Duration};
use tracing::{instrument::WithSubscriber, Dispatch};

/// The lines that `work` writes.
pub(super) async fn lines(work: impl Future<Output = ()>) -> Vec<String> {
    let logs = Capture::default();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).without_time();
    let subscriber: Dispatch = subscriber.with_writer(logs.clone()).finish().into();
    // Without a second dispatcher a parallel test without a subscriber could switch the callsite off.
    let _second = Dispatch::new(tracing_subscriber::registry());
    work.with_subscriber(subscriber).await;
    let text = logs.text();
    text.lines().map(|line| line.trim_start().into()).collect()
}

#[tokio::test]
async fn version_and_path_events_keep_their_names() {
    let f = fixture(vec![
        master_version_reply("v1"),
        signal_reply("16", "MASTER_VERSION_MISMATCH"),
        // The next call asks again and hears the same version.
        master_version_reply("v1"),
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        signal_reply("16", "CLIENT_UPDATE_REQUIRED"),
        // Two failed refreshes open the path.
        unavailable_reply(),
        empty_profile_reply(),
        unavailable_reply(),
        unavailable_reply(),
        unavailable_reply(),
        empty_profile_reply(),
    ])
    .await;
    let mut cfg = single_account_config();
    cfg.account_pool.failure_threshold = 2;
    let c = client(&f, cfg);
    let lines = lines(async {
        for _ in 0..3 {
            assert!(profile_call(&c).await.is_err());
        }
        c.age_version_for_test(Duration::from_secs(601)).await;
        profile_call(&c).await.unwrap();
        c.age_version_for_test(Duration::from_secs(31)).await;
        assert!(profile_call(&c).await.is_err());
        for succeeds in [false, true] {
            c.test_path(false).expire_for_test();
            assert_eq!(profile_call(&c).await.is_ok(), succeeds);
        }
    })
    .await;
    assert_eq!(
        lines,
        [
            r#"WARN sirius_game::version: game reported a stale Master version; refreshing before the next call error_code="MASTER_VERSION_MISMATCH" region="jp" status=16"#,
            r#"WARN sirius_game::version: Version returned the Master version the game reported as stale error_code="MASTER_VERSION_MISMATCH" region="jp""#,
            r#"WARN sirius_game::version: game requires a newer client; raise client_version error_code="CLIENT_UPDATE_REQUIRED" region="jp" status=16"#,
            r#"WARN sirius_game::version: Master version refresh failed; keeping the previous version headers error_code="upstream_grpc" region="jp""#,
            r#"WARN sirius_game::version: Master version refresh failed; keeping the previous version headers error_code="upstream_grpc" region="jp""#,
            r#"WARN sirius_game::path: Upstream path reached the failure threshold; refusing calls until a probe succeeds event="upstream_path_opened" region="jp" error_code="upstream_grpc" cooldown_ms=5000"#,
            r#"WARN sirius_game::path: Upstream path probe failed; still refusing calls event="upstream_path_probe_failed" region="jp" error_code="upstream_grpc" cooldown_ms=5000"#,
            r#"INFO sirius_game::path: Upstream path recovered event="upstream_path_recovered" region="jp""#,
        ]
    );
}

#[tokio::test]
async fn login_events_keep_their_names() {
    let mut e = global::env(Region::En).await;
    let directory = tempfile::tempdir().unwrap();
    let lines = lines(async {
        // Refused by the SDK, and not asked again after a reload.
        e.sdk.codes.lock().unwrap().push_back(500_001);
        let c = GameClient::for_test(e.cfg.clone());
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        c.reload_accounts().await.unwrap();
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        // Refused by the game, then logged in, then asked too early for another login.
        let login = e.cfg.global_login.as_mut().unwrap();
        login.login_min_interval_seconds = 3600;
        let refusals = [(13, "FIXTURE_CODE"), (13, "")];
        e.script.login_errors.lock().unwrap().extend(refusals);
        for _ in refusals {
            let c = GameClient::for_test(e.cfg.clone());
            assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        }
        let c = GameClient::for_test(e.cfg.clone());
        c.call(PLAYER_DATA, json!({})).await.unwrap();
        let expired = (16, "TOKEN_ILLEGAL");
        e.script.call_errors.lock().unwrap().push_back(expired);
        for _ in 0..2 {
            assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
        }
        // The identity file names another player.
        let pin = json!({"en": {"expected_player_id": "someone-else"}});
        e.cfg.accounts[0].global_identity_file = Some(identity_file(directory.path(), pin));
        let c = GameClient::for_test(e.cfg.clone());
        assert!(c.call(PLAYER_DATA, json!({})).await.is_err());
    })
    .await;
    assert_eq!(
        lines,
        [
            r#"WARN sirius_game::login::revalidate: Global SDK cache.login failed; no retry error_code="SDK_REFUSED" sdk_code=500001 account=en-guest region="en""#,
            r#"WARN sirius_game::login::revalidate: Global SDK identity is under an earlier refusal; not retried before sdk_refusal_retry_seconds error_code="SDK_REFUSED" sdk_code=500001 account=en-guest region="en""#,
            r#"WARN sirius_game::login::player_login: Global PlayerLogin failed; no retry error_code="FIXTURE_CODE" account=en-guest region="en""#,
            r#"WARN sirius_game::login::player_login: Global PlayerLogin failed; no retry error_code="global_login_failed" account=en-guest region="en""#,
            r#"INFO sirius_game::login::player_login: Global PlayerLogin succeeded account=en-guest region="en" new_player=true"#,
            r#"WARN sirius_game::login::player_login: Global login deferred by the login interval or daily cap error_code="global_login_rate_limited" account=en-guest region="en""#,
            r#"ERROR sirius_game::login::player_login: Global PlayerLogin returned a different player than the identity file pins; account disabled error_code="PLAYER_MISMATCH" account=en-guest region="en""#,
        ]
    );
}
