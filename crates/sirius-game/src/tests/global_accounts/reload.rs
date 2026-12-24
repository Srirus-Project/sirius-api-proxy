//! What a reload of the accounts keeps of their logins, and what it does not.

use crate::{
    tests::support::{
        count,
        global::{env, status, Env},
        write_private,
    },
    GameClient,
};
use serde_json::{json, Value};
use sirius_core::{
    error::AppError,
    region::Region,
    rpc::{PLAYER_DATA, PLAYER_LOGIN},
};
use sirius_global_sdk::{Identity, CACHE_LOGIN};
use std::{path::Path, sync::Arc};

/// Changes a value of an identity file, or adds it.
fn edit(path: &Path, section: &str, key: &str, value: Value) {
    let mut identity: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    identity[section][key] = value;
    write_private(path, &identity);
}

fn identity_path(e: &Env) -> &Path {
    e.cfg.accounts[0].global_identity_file.as_ref().unwrap()
}

/// The credential of the last request to the game.
fn last_credential(e: &Env) -> String {
    let received = e.f.received.lock().unwrap();
    let headers = &received.last().unwrap().1;
    headers["x-player-credential"].to_str().unwrap().into()
}

async fn read(c: &Arc<GameClient>) -> Result<Value, AppError> {
    c.call(PLAYER_DATA, json!({})).await
}

#[tokio::test]
async fn an_unchanged_account_keeps_its_session_and_loses_its_failures() {
    let mut e = env(Region::En).await;
    let login = e.cfg.global_login.as_mut().unwrap();
    // Another login would have to wait for an hour.
    login.login_min_interval_seconds = 3600;
    let c = GameClient::for_test(e.cfg.clone());
    read(&c).await.unwrap();
    e.script.call_errors.lock().unwrap().push_back((13, ""));
    assert!(read(&c).await.is_err());
    let before = status(&c);
    assert_eq!(before["consecutive_failures"], 1);
    let reloaded = c.reload_accounts().await.unwrap();
    assert_eq!(reloaded["generation"], 2);
    let after = status(&c);
    assert_eq!(after["session_state"], "active");
    assert_eq!(after["last_login_at"], before["last_login_at"]);
    assert_eq!(after["logins_24h"], 1);
    assert_eq!(after["consecutive_failures"], 0);
    read(&c).await.unwrap();
    assert_eq!(last_credential(&e), "SECRETCRED-en-1");
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(e.sdk.count(CACHE_LOGIN), 1);
}

#[tokio::test]
async fn only_the_account_whose_file_has_changed_logs_in_again() {
    let mut e = env(Region::En).await;
    let other = identity_path(&e).with_file_name("other.json");
    std::fs::copy(identity_path(&e), &other).unwrap();
    edit(&other, "sdk", "uid", json!("7318842197"));
    let mut account = e.cfg.accounts[0].clone();
    account.name = "other".into();
    account.global_identity_file = Some(other.clone());
    e.cfg.accounts.push(account);
    let c = GameClient::for_test(e.cfg.clone());
    let names = ["en-guest", "other"];
    for name in names {
        c.call_account(name, PLAYER_DATA).await.unwrap();
    }
    edit(&other, "device", "unity_device_id", json!("another-device"));
    let accounts = c.reload_accounts().await.unwrap()["accounts"].clone();
    assert_eq!(accounts[0]["session_state"], "active");
    assert_eq!(accounts[1]["session_state"], "relogin_pending");
    assert_eq!(accounts[1]["logins_24h"], 1);
    for (name, credential) in names
        .into_iter()
        .zip(["SECRETCRED-en-1", "SECRETCRED-en-3"])
    {
        c.call_account(name, PLAYER_DATA).await.unwrap();
        assert_eq!(last_credential(&e), credential);
    }
    assert_eq!(count(&e.f, PLAYER_LOGIN), 3);
    // The SDK does not see the device of the game.
    assert_eq!(e.sdk.count(CACHE_LOGIN), 2);
}

#[tokio::test]
async fn a_session_lasts_as_long_as_what_its_login_depends_on() {
    let pin = |player: &str| json!({ "expected_player_id": player });
    let edits = [
        ("sdk", "id_token", json!("SECRETIDTOKEN-other"), "active"),
        ("players", "hk", pin("someone-else"), "active"),
        ("players", "en", pin("PLAYERID-en"), "relogin_pending"),
        ("device", "udid", json!("other"), "relogin_pending"),
        ("sdk", "access_key", json!("SECRETKEY"), "relogin_pending"),
        // Another user, about whom nothing is known.
        ("sdk", "uid", json!("7318842197"), "none"),
    ];
    for (section, key, value, state) in edits {
        let e = env(Region::En).await;
        let c = GameClient::for_test(e.cfg.clone());
        read(&c).await.unwrap();
        edit(identity_path(&e), section, key, value);
        c.reload_accounts().await.unwrap();
        assert_eq!(status(&c)["session_state"], state, "{section} {key}");
        read(&c).await.unwrap();
        let logins = if state == "active" { 1 } else { 2 };
        assert_eq!(count(&e.f, PLAYER_LOGIN), logins, "{section} {key}");
    }
}

#[tokio::test]
async fn an_account_that_was_turned_away_logs_in_anew_after_a_reload() {
    // The game disables the account and leaves its session, or ends that as well.
    for (refusal, kept) in [((7, ""), true), ((7, "BAN_ACCOUNT"), false)] {
        let e = env(Region::En).await;
        let c = GameClient::for_test(e.cfg.clone());
        read(&c).await.unwrap();
        e.script.call_errors.lock().unwrap().push_back(refusal);
        assert!(read(&c).await.is_err());
        assert_eq!(status(&c)["disabled"], true);
        let account = c.accounts.lock().unwrap().find("en-guest").unwrap();
        assert_eq!(account.auth().is_some(), kept);
        c.reload_accounts().await.unwrap();
        assert_eq!(status(&c)["session_state"], "relogin_pending");
        read(&c).await.unwrap();
        assert_eq!(last_credential(&e), "SECRETCRED-en-2");
    }
    // The SDK refuses the identity in another region while this one still has its session.
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    read(&c).await.unwrap();
    let identity = Identity::load(identity_path(&e)).unwrap();
    c.sdk_sessions.session(&identity.sdk).refused(900_200);
    assert_eq!(status(&c)["disabled"], false);
    c.reload_accounts().await.unwrap();
    assert!(matches!(read(&c).await, Err(AppError::AccountUnavailable)));
    assert_eq!(status(&c)["last_error_code"], "SDK_REFUSED");
    assert_eq!(count(&e.f, PLAYER_LOGIN), 1);
    assert_eq!(count(&e.f, PLAYER_DATA), 1);
}

#[tokio::test]
async fn a_reload_does_not_forget_that_the_last_session_was_invalid() {
    let e = env(Region::En).await;
    let c = GameClient::for_test(e.cfg.clone());
    read(&c).await.unwrap();
    let invalid = (16, "TOKEN_ILLEGAL");
    e.script.call_errors.lock().unwrap().push_back(invalid);
    assert!(read(&c).await.is_err());
    c.reload_accounts().await.unwrap();
    assert_eq!(status(&c)["session_state"], "relogin_pending");
    e.script.call_errors.lock().unwrap().push_back(invalid);
    assert!(read(&c).await.is_err());
    assert_eq!(status(&c)["disabled"], true);
    // A reload of the disabled account does.
    c.reload_accounts().await.unwrap();
    e.script.call_errors.lock().unwrap().push_back(invalid);
    assert!(read(&c).await.is_err());
    assert_eq!(status(&c)["disabled"], false);
}
