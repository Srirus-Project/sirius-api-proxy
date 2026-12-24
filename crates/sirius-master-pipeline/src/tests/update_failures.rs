//! What the status document and the log say about a failed update: which part, why, and what is still
//! known from before.

use super::support::{cdn, run_updater, update_settings, updater, with_password, Announcement};
use crate::update::{MasterUpdater, Settings};
use serde_json::{json, Value};
use sirius_master::{
    fixtures::{master_fixture, remote_master_manifest},
    store::WriterLock,
};
use sirius_testkit::{
    capture::lines,
    cdn::{cdn_fixture, cdn_reply},
    game_server::{Fixture, Reply},
};
use std::{path::Path, time::Duration};

/// The manifest and the table of [`cdn`], changed by `change`.
async fn changed_cdn(change: impl FnOnce(&mut Value, &mut Vec<u8>)) -> Fixture {
    let mut manifest = serde_json::from_slice(&remote_master_manifest()).unwrap();
    let mut table = master_fixture().2.to_vec();
    change(&mut manifest, &mut table);
    let manifest = serde_json::to_vec(&manifest).unwrap();
    cdn_fixture(vec![cdn_reply(manifest), cdn_reply(table)]).await
}
fn refusal(status: u16) -> Reply {
    let mut reply = cdn_reply(vec![]);
    reply.http_status = status;
    reply
}
fn announcements(cdn: &Fixture, count: usize) -> Vec<Announcement> {
    vec![Ok(with_password(&cdn.url)); count]
}
/// The status document after an update that has to fail.
async fn failed(settings: Settings, cdn: &Fixture) -> Value {
    let (updater, hub) = updater(settings, announcements(cdn, 1));
    assert!(updater.update_once().await.is_err());
    let status = hub.update_status();
    assert_eq!(status["status"], "failed");
    assert_eq!(status["consecutive_failures"], 1);
    assert_eq!(status["last_error"]["at"], status["completed_at"]);
    status
}
/// The step, the code and the text of a failure.
fn told(status: &Value) -> [&str; 3] {
    let error = &status["last_error"];
    [&error["step"], &error["code"], &status["error"]].map(|value| value.as_str().unwrap())
}

const STORE: &str = "Master validation or storage failed";

#[tokio::test]
async fn failures_with_the_same_text_have_different_codes() {
    let unknown_field = changed_cdn(|manifest, _| manifest["added"] = json!("by the game")).await;
    let wrong_hash = changed_cdn(|_, table| table[33] ^= 1).await;
    let too_large = cdn_fixture(vec![cdn_reply(vec![b' '; 1024 * 1024 + 1])]).await;
    for (cdn, step, code) in [
        (&unknown_field, "manifest", "invalid_format"),
        (&wrong_hash, "decode", "integrity"),
        (&too_large, "manifest", "size_limit"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let status = failed(update_settings(&cdn.url, root.path()), cdn).await;
        assert_eq!(told(&status), [step, code, STORE]);
    }

    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let mut settings = update_settings(&cdn.url, root.path());
    settings.secrets.key = [9; 32];
    let status = failed(settings, &cdn).await;
    assert_eq!(told(&status), ["decode", "decryption", STORE]);

    let writer = WriterLock::acquire(root.path()).unwrap();
    let status = failed(update_settings(&cdn.url, root.path()), &cdn).await;
    assert_eq!(told(&status), ["lock", "writer_busy", STORE]);
    drop(writer);

    let file = root.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let status = failed(update_settings(&cdn.url, &file), &cdn).await;
    assert_eq!(told(&status), ["lock", "storage", STORE]);
    // Neither a path nor an address nor a credential.
    let text = status.to_string();
    for private in [root.path().to_str().unwrap(), &cdn.url, "fixture-"] {
        assert!(!text.contains(private), "{text}");
    }
}

#[tokio::test]
async fn an_answer_of_the_cdn_is_told_with_its_step() {
    let manifest = || cdn_reply(remote_master_manifest());
    for (replies, step) in [
        (vec![refusal(404)], "manifest"),
        (vec![manifest(), refusal(404)], "download"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let cdn = cdn_fixture(replies).await;
        let status = failed(update_settings(&cdn.url, root.path()), &cdn).await;
        let text = "Master CDN returned HTTP 404";
        assert_eq!(told(&status), [step, "http_status", text]);
    }
}

#[tokio::test]
async fn a_deadline_names_the_step_that_took_too_long() {
    let root = tempfile::tempdir().unwrap();
    let mut table = cdn_reply(master_fixture().2.to_vec());
    table.delay = Duration::from_secs(30);
    let cdn = cdn_fixture(vec![cdn_reply(remote_master_manifest()), table]).await;
    let settings = update_settings(&cdn.url, root.path());
    let (mut updater, hub) = updater(settings, announcements(&cdn, 1));
    let (deadline, interval) = (Duration::from_secs(1), Duration::from_secs(60));
    MasterUpdater::test_timing(&mut updater, deadline, interval);
    assert!(updater.update_once().await.is_err());
    let text = "Master update exceeded its deadline";
    assert_eq!(told(&hub.update_status()), ["download", "timeout", text]);
}

/// The keys of [`crate::status::Progress`] in a document.
fn progress(document: &Value) -> [Value; 4] {
    let keys = [
        "last_checked_at",
        "last_success_at",
        "consecutive_failures",
        "last_error",
    ];
    keys.map(|key| document[key].clone())
}

#[tokio::test]
async fn a_failed_and_a_running_update_keep_the_last_success() {
    let root = tempfile::tempdir().unwrap();
    let mut replies = vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ];
    replies.extend([refusal(403), refusal(403)]);
    let cdn = cdn_fixture(replies).await;
    let mut announcements = announcements(&cdn, 6);
    for announcement in &mut announcements[2..4] {
        announcement.as_mut().unwrap().version = "newer".into();
    }
    let settings = update_settings(&cdn.url, root.path());
    let (updater, hub) = updater(settings, announcements);
    updater.update_once().await.unwrap();
    let success = hub.update_status();
    let time = &success["completed_at"];
    assert_eq!(
        progress(&success),
        [time.clone(), time.clone(), json!(0), Value::Null]
    );
    for failures in 1..=2 {
        updater.update_once().await.unwrap_err();
        let failure = hub.update_status();
        assert_eq!(failure["last_success_at"], *time);
        assert_eq!(failure["last_checked_at"], failure["completed_at"]);
        assert_eq!(failure["consecutive_failures"], failures);
    }
    let failure = hub.update_status();
    // Polled once, the next pass has said that it runs and works in the background.
    {
        let mut update = std::pin::pin!(updater.update_once());
        assert!(futures::poll!(update.as_mut()).is_pending());
        let running = hub.update_status();
        assert_eq!(running["status"], "running");
        assert_eq!(progress(&running), progress(&failure));
        assert_eq!(update.await.unwrap()["action"], "unchanged");
    }
    let recovered = hub.update_status();
    assert_eq!(recovered["consecutive_failures"], 0);
    assert_eq!(recovered["last_success_at"], recovered["completed_at"]);
    // It says what went wrong last, and its time is before the one of the success.
    assert_eq!(recovered["last_error"], failure["last_error"]);
}

#[tokio::test]
async fn the_log_has_the_code_and_the_step_of_a_failure() {
    const FAILED: &str = "WARN sirius_master_pipeline::update::worker: Master update failed; keeping installed snapshot";
    let run = |cdn: &Fixture, root: &Path| {
        let settings = update_settings(&cdn.url, root);
        let announcements = announcements(cdn, 1);
        lines(async {
            run_updater(settings, announcements).await;
        })
    };
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![refusal(403)]).await;
    assert_eq!(
        run(&cdn, root.path()).await,
        [format!(
            r#"{FAILED} error_code="http_status" stage="manifest" status=403"#
        )]
    );
    let cdn = changed_cdn(|_, table| table[33] ^= 1).await;
    assert_eq!(
        run(&cdn, root.path()).await,
        [format!(r#"{FAILED} error_code="integrity" stage="decode""#)]
    );
}
