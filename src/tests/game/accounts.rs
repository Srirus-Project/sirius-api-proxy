//! Static accounts: sessions, pool selection, cooldown and reload.

use crate::{
    client::{GameClient, VERSION},
    error::AppError,
    tests::support::{
        account_config, application_error_reply, client, config, empty_profile_reply, fixture,
        framed, message, pool_config, strict_single_account_config, wait_for_requests,
        whoami_reply, Reply,
    },
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn identity_mismatch_or_failed_auth_never_fetches_private_data() {
    use crate::client::PLAYER_DATA;
    for mut reply in [whoami_reply("wrong-account"), whoami_reply("")] {
        let f = fixture(vec![Reply::version(), reply.clone()]).await;
        assert!(matches!(
            client(&f, account_config())
                .call(PLAYER_DATA, json!({}))
                .await,
            Err(AppError::Protocol)
        ));
        assert_eq!(f.received.lock().unwrap().len(), 2);
        reply.trailers.insert("grpc-status", "16".parse().unwrap());
        let f = fixture(vec![Reply::version(), reply]).await;
        assert!(matches!(
            client(&f, account_config())
                .call(PLAYER_DATA, json!({}))
                .await,
            Err(AppError::Grpc(16))
        ));
        assert_eq!(f.received.lock().unwrap().len(), 2);
    }
    let f = fixture(vec![]).await;
    assert!(matches!(
        client(&f, config()).call(PLAYER_DATA, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    assert!(f.received.lock().unwrap().is_empty());
}

#[tokio::test]
async fn session_lock_controls_overlap_of_different_authenticated_apis() {
    use crate::client::{PROFILE, WHOAMI};
    for locked in [true, false] {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut identity = whoami_reply("ranking-account");
        identity.gate = Some(gate.clone());
        let mut profile = Reply::version();
        profile.bytes = framed(message("app.friend.FindByProfileIDResponse", json!({})));
        let f = fixture(vec![Reply::version(), identity, profile]).await;
        let mut cfg = account_config();
        cfg.session_lock = locked;
        let c = client(&f, cfg);
        c.call(VERSION, json!({})).await.unwrap();
        let first_client = c.clone();
        let first = tokio::spawn(async move { first_client.call(WHOAMI, json!({})).await });
        wait_for_requests(&f, 2).await;
        let second_client = c.clone();
        let second = tokio::spawn(async move {
            second_client
                .call(PROFILE, json!({"playerProfileId":"123"}))
                .await
        });
        if locked {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(f.received.lock().unwrap().len(), 2);
            assert!(!second.is_finished());
        } else {
            wait_for_requests(&f, 3).await;
            // The second request reached the server while Whoami is still blocked.
            assert!(!first.is_finished());
        }
        gate.add_permits(1);
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(f.received.lock().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn unlocked_authenticated_bootstrap_is_single_flight() {
    use crate::client::WHOAMI;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut version = Reply::version();
    version.gate = Some(gate.clone());
    let f = fixture(vec![
        version,
        whoami_reply("ranking-account"),
        whoami_reply("ranking-account"),
    ])
    .await;
    let mut cfg = account_config();
    cfg.session_lock = false;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call(WHOAMI, json!({})).await });
    wait_for_requests(&f, 1).await;
    let b = c.clone();
    let second = tokio::spawn(async move { b.call(WHOAMI, json!({})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(f.received.lock().unwrap().len(), 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    second.await.unwrap().unwrap();
    let received = f.received.lock().unwrap();
    assert_eq!(received.len(), 3);
    assert_eq!(received.iter().filter(|r| r.0 == VERSION).count(), 1);
}

#[tokio::test]
async fn pool_balances_accounts_and_keeps_each_session_serialized() {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        blocked,
        empty_profile_reply(),
        whoami_reply("player-one"),
    ])
    .await;
    let c = client(&f, pool_config());
    c.call(VERSION, json!({})).await.unwrap();
    let a = c.clone();
    let first = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"123"}))
            .await
    });
    wait_for_requests(&f, 2).await;
    // A different account can complete while account one is blocked.
    tokio::time::timeout(
        Duration::from_secs(2),
        c.call(crate::client::PROFILE, json!({"playerProfileId":"456"})),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!first.is_finished());
    let a = c.clone();
    let same = tokio::spawn(async move { a.call_account("one", crate::client::WHOAMI).await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(f.received.lock().unwrap().len(), 3);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    same.await.unwrap().unwrap();
    let seen = f.received.lock().unwrap();
    assert!(!seen[0].1.contains_key("x-player-id"));
    assert_eq!(seen[1].1["x-player-id"], "player-one");
    assert_eq!(seen[2].1["x-player-id"], "player-two");
    assert_eq!(seen[3].1["x-player-id"], "player-one");
    let status = c.account_status().unwrap().to_string();
    assert!(!status.contains("player-one"));
    assert!(!status.contains("secret-one"));
}

fn write_account_file(path: &std::path::Path, player: &str, key: &str) {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
    use std::io::Write;
    write!(temp, "{}", json!({"player_id":player,"credential":key})).unwrap();
    temp.persist(path).unwrap();
}

#[tokio::test]
async fn pool_reload_drains_active_calls_and_rolls_back_invalid_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("account.json");
    write_account_file(&path, "old-player", "old-key");
    let mut cfg = config();
    cfg.accounts.push(crate::accounts::AccountConfig {
        name: "primary".into(),
        player_id_env: None,
        credential_env: None,
        credentials_file: Some(path.clone()),
        global_identity_file: None,
    });
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut identity = whoami_reply("old-player");
    identity.gate = Some(gate.clone());
    let f = fixture(vec![
        Reply::version(),
        identity,
        whoami_reply("new-player"),
        whoami_reply("new-player"),
    ])
    .await;
    let c = client(&f, cfg);
    let a = c.clone();
    let first = tokio::spawn(async move { a.call_account("primary", crate::client::WHOAMI).await });
    wait_for_requests(&f, 2).await;
    write_account_file(&path, "new-player", "new-key");
    let a = c.clone();
    let reload = tokio::spawn(async move { a.reload_accounts().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!reload.is_finished());
    assert_eq!(c.account_status().unwrap()["generation"], 1);
    gate.add_permits(1);
    first.await.unwrap().unwrap();
    assert_eq!(reload.await.unwrap().unwrap()["generation"], 2);
    c.call_account("primary", crate::client::WHOAMI)
        .await
        .unwrap();
    std::fs::write(&path, "invalid-secret-file").unwrap();
    assert!(c.reload_accounts().await.is_err());
    assert_eq!(c.account_status().unwrap()["generation"], 2);
    c.call_account("primary", crate::client::WHOAMI)
        .await
        .unwrap();
    let seen = f.received.lock().unwrap();
    assert_eq!(seen[1].1["x-player-credential"], "old-key");
    assert_eq!(seen[2].1["x-player-credential"], "new-key");
    assert_eq!(seen[3].1["x-player-credential"], "new-key");
}

#[tokio::test]
async fn pool_timeout_cools_down_and_recovers_without_losing_reservations() {
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    cfg.account_pool.failure_threshold = 1;
    cfg.account_pool.cooldown_seconds = 1;
    let mut slow = empty_profile_reply();
    slow.delay = Duration::from_millis(500);
    let f = fixture(vec![Reply::version(), slow, empty_profile_reply()]).await;
    let mut c = client(&f, cfg);
    GameClient::set_test_timeout(&mut c, Duration::from_millis(100));
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Timeout)
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["active_calls"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::AccountUnavailable)
    ));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        0
    );
}

#[test]
fn pool_rejects_duplicate_identity_mixed_sources_and_unsafe_credentials_files() {
    let mut cfg = pool_config();
    cfg.player_id_env = Some("legacy".into());
    assert!(cfg.validate().is_err());
    cfg.player_id_env = None;
    cfg.accounts[1].name = "one".into();
    assert!(cfg.validate().is_err());
    cfg.accounts[1].name = "two".into();
    std::env::set_var(
        cfg.accounts[1].player_id_env.as_ref().unwrap(),
        "player-one",
    );
    assert!(crate::accounts::Pool::load(&cfg.game_settings(), 1).is_err());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("credentials.json");
    write_account_file(&path, "file-player", "file-key");
    cfg.accounts.truncate(1);
    cfg.accounts[0].credentials_file = Some(path.clone());
    assert!(cfg.validate().is_err());
    cfg.accounts[0].player_id_env = None;
    cfg.accounts[0].credential_env = None;
    assert!(crate::accounts::Pool::load(&cfg.game_settings(), 1).is_ok());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(crate::accounts::Pool::load(&cfg.game_settings(), 1).is_err());
    }
}

#[tokio::test]
async fn pool_bootstrap_failure_and_caller_cancellation_do_not_poison_health() {
    let mut failed_version = Reply::version();
    failed_version
        .trailers
        .insert("grpc-status", "16".parse().unwrap());
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let mut blocked = empty_profile_reply();
    blocked.gate = Some(gate.clone());
    let f = fixture(vec![failed_version, Reply::version(), blocked]).await;
    let mut cfg = pool_config();
    cfg.accounts.truncate(1);
    let c = client(&f, cfg);
    assert!(matches!(
        c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}))
            .await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["disabled"],
        false
    );
    let a = c.clone();
    let task = tokio::spawn(async move {
        a.call(crate::client::PROFILE, json!({"playerProfileId":"2"}))
            .await
    });
    wait_for_requests(&f, 3).await;
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["active_calls"],
        1
    );
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["active_calls"], 0);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    tokio::time::timeout(Duration::from_secs(2), c.reload_accounts())
        .await
        .unwrap()
        .unwrap();
    gate.add_permits(1);
}

#[tokio::test]
async fn jp_player_not_found_outside_the_proven_case_is_unchanged() {
    let f = fixture(vec![
        Reply::version(),
        application_error_reply("5", "PLAYER_NOT_FOUND"),
        application_error_reply("2", "PLAYER_NOT_EXISTS"),
        application_error_reply("2", ""),
        application_error_reply("2", "PLAYER_NOT_FOUND"),
        application_error_reply("13", "PLAYER_NOT_FOUND"),
    ])
    .await;
    let c = client(&f, strict_single_account_config());
    c.call(VERSION, json!({})).await.unwrap();
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    assert!(matches!(profile().await, Err(AppError::Grpc(5))));
    assert!(matches!(profile().await, Err(AppError::Grpc(2))));
    assert!(matches!(profile().await, Err(AppError::Grpc(2))));
    // JP event_deck: the client expects no application code there, so it stays 502.
    assert!(matches!(
        c.call(
            crate::client::EVENT_DECK,
            json!({"eventId":"1","playerId":"player-42"})
        )
        .await,
        Err(AppError::Grpc(2))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["disabled"], false);
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    // Other statuses keep today's account handling.
    assert!(matches!(profile().await, Err(AppError::Grpc(13))));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        1
    );
}

#[test]
fn account_path_charges_are_withdrawn_only_for_their_streak() {
    use crate::accounts::{Charge, PoolPolicy};
    let policy = PoolPolicy {
        failure_threshold: 2,
        cooldown_seconds: 60,
    };
    let mut pool = crate::accounts::Pool::load(&pool_config().game_settings(), 1).unwrap();
    let lease = pool.select(Some("one"), false).unwrap();
    let report = |error: AppError, charge: Charge| {
        lease.report(&Err(error), None, &policy, None, charge);
    };
    let one = |pool: &crate::accounts::Pool| {
        let status = serde_json::to_value(pool.status()).unwrap()[0].clone();
        (
            status["consecutive_failures"].as_u64().unwrap(),
            status["cooldown_remaining_seconds"].as_u64().unwrap() > 0,
            status["disabled"].as_bool().unwrap(),
        )
    };
    // gRPC 13 is always the account's; the timeout belongs to path streak 1.
    report(AppError::Grpc(13), Charge::Account { streak: Some(1) });
    report(AppError::Timeout, Charge::Account { streak: Some(1) });
    assert_eq!(one(&pool), (2, true, false));
    pool.revoke_path_failures(2, &policy);
    assert_eq!(one(&pool), (2, true, false));
    pool.revoke_path_failures(1, &policy);
    assert_eq!(one(&pool), (1, false, false));
    assert!(lease.account.available());
    // Nothing is charged while the path pays; charges outside a streak are never withdrawn.
    report(AppError::Transport, Charge::Path);
    assert_eq!(one(&pool), (1, false, false));
    report(AppError::Protocol, Charge::Account { streak: None });
    pool.revoke_path_failures(1, &policy);
    assert_eq!(one(&pool), (2, true, false));
    // Signal cooldowns and disabling are never lifted.
    lease.report(&Ok(json!({})), None, &policy, None, Charge::Path);
    assert_eq!(one(&pool), (0, false, false));
    lease
        .account
        .cool_down(std::time::Instant::now() + Duration::from_secs(60));
    report(AppError::Grpc(14), Charge::Account { streak: Some(3) });
    pool.revoke_path_failures(3, &policy);
    assert_eq!(one(&pool), (0, true, false));
    report(AppError::Grpc(16), Charge::Account { streak: Some(3) });
    report(AppError::Timeout, Charge::Account { streak: Some(3) });
    pool.revoke_path_failures(3, &policy);
    assert_eq!(one(&pool), (1, true, true));
}

#[test]
fn pool_peek_matches_select_without_rotating_or_counting() {
    let mut pool = crate::accounts::Pool::load(&pool_config().game_settings(), 1).unwrap();
    let names = |accounts: Vec<Arc<crate::accounts::Account>>| {
        accounts.iter().map(|a| a.name.clone()).collect::<Vec<_>>()
    };
    let active = |pool: &crate::accounts::Pool| {
        serde_json::to_value(pool.status()).unwrap()[0]["active_calls"]
            .as_u64()
            .unwrap()
    };
    for _ in 0..2 {
        assert_eq!(pool.peek_public().unwrap().name, "one");
    }
    assert_eq!(active(&pool), 0);
    assert_eq!(names(pool.rotation()), ["one", "two"]);
    let first = pool.select(None, false).unwrap();
    assert_eq!(first.account.name, "one");
    assert_eq!(active(&pool), 1);
    // The next lease rotates to the idle account; peek agrees and still leases nothing.
    assert_eq!(pool.peek_public().unwrap().name, "two");
    assert_eq!(names(pool.rotation()), ["two", "one"]);
    let second = pool.select(None, false).unwrap();
    assert_eq!(second.account.name, "two");
    drop(second);
    // Fewest active calls wins over rotation order.
    assert_eq!(pool.peek_public().unwrap().name, "two");
    assert_eq!(pool.select(None, false).unwrap().account.name, "two");
    drop(first);
    pool.find("two")
        .unwrap()
        .cool_down(std::time::Instant::now() + Duration::from_secs(60));
    assert_eq!(pool.peek_public().unwrap().name, "one");
    pool.cool_down_all_for_test(Duration::from_secs(60));
    assert!(pool.peek_public().is_none());
    assert!(matches!(
        pool.select(None, false),
        Err(AppError::AccountUnavailable)
    ));
    // Retained entries do not depend on health: the rotation still lists every account.
    assert_eq!(names(pool.rotation()).len(), 2);
    let empty = crate::accounts::Pool::load(&config().game_settings(), 1).unwrap();
    assert!(empty.peek_public().is_none());
    assert!(empty.rotation().is_empty());
}
