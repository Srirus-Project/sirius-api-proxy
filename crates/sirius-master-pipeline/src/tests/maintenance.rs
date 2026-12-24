//! Maintenance is a state of the game: the updater waits for its end and nothing has failed.

use super::support::{announced, cdn, run_updater, update_settings, updater, with_password};
use crate::{target::TargetError, update::UpdateError};
use futures::FutureExt;
use sirius_master::store::WriterLock;
use sirius_testkit::{capture::lines, cdn::cdn_fixture};

const STARTED: &str = r#"WARN sirius_master_pipeline::update::worker: The game is under maintenance; Master update waits for its end event="master_update_maintenance_started""#;
const ENDED: &str = r#"INFO sirius_master_pipeline::update::worker: The game no longer reports maintenance to the Master update event="master_update_maintenance_ended""#;
const COMPLETED: &str =
    "INFO sirius_master_pipeline::update::worker: Master update check completed";

#[tokio::test]
async fn maintenance_is_a_state_of_its_own_and_not_a_failure() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let (updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
        vec![
            Err(TargetError::Maintenance),
            Err(TargetError::Unavailable),
            // Announced, but without a password for its CDN.
            Ok(announced(&cdn.url, None)),
            Err(TargetError::Maintenance),
            Err(TargetError::Maintenance),
        ],
    );
    let mut since = Vec::new();
    for (maintenance, failures) in [(true, 0), (false, 1), (false, 2), (true, 2), (true, 2)] {
        let error = updater.update_once().await.unwrap_err();
        assert_eq!(matches!(error, UpdateError::Maintenance), maintenance);
        assert_eq!(matches!(error, UpdateError::Target), !maintenance);
        let status = hub.update_status();
        let (name, text) = match maintenance {
            true => ("maintenance", "the game is under maintenance"),
            false => (
                "failed",
                "Master version or approved CDN credential is unavailable",
            ),
        };
        assert_eq!(status["status"], name);
        assert_eq!(status["error"], text);
        assert_eq!(status["consecutive_failures"], failures);
        assert_eq!(status["last_checked_at"], status["completed_at"]);
        assert_eq!(status["last_error"].is_null(), failures == 0);
        since.push(status.get("maintenance_since").cloned());
    }
    // A game that does not answer may still be under maintenance. One that announces a version is not,
    // so the second maintenance has a beginning of its own and keeps it.
    assert!(since[0].is_some() && since[1] == since[0] && since[2].is_none());
    assert!(since[3].is_some() && since[3] != since[0]);
    assert_eq!(since[4], since[3]);
    assert!(cdn.received.lock().unwrap().is_empty());
    assert!(hub.installed_for_notices().now_or_never().is_none());
}

#[tokio::test]
async fn the_log_has_the_start_and_the_end_of_a_maintenance_once() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = with_password(&cdn.url);
    let settings = update_settings(&cdn.url, root.path());
    let mut announcements = vec![Err(TargetError::Maintenance); 3];
    announcements.extend([Ok(target.clone()), Ok(target.clone()), Ok(target)]);
    let lines = lines(async {
        let hub = run_updater(settings, announcements).await;
        let status = hub.update_status();
        assert_eq!(status["consecutive_failures"], 0);
        assert!(status["last_success_at"].is_string());
        assert!(status.get("maintenance_since").is_none());
    })
    .await;
    // Installed, and unchanged in the next pass.
    assert_eq!(lines, [STARTED, ENDED, COMPLETED, COMPLETED]);
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
}

/// A failure does not show that the game is back, so it is logged and the maintenance goes on.
#[tokio::test]
async fn a_failure_after_a_maintenance_is_logged_with_its_reason() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let settings = update_settings(&cdn.url, root.path());
    let maintenance = || Err(TargetError::Maintenance);
    let announcements = vec![maintenance(), Err(TargetError::Unavailable), maintenance()];
    let lines = lines(async {
        run_updater(settings, announcements).await;
    })
    .await;
    let failed = r#"WARN sirius_master_pipeline::update::worker: Master update failed; keeping installed snapshot error_code="target_unavailable" stage="version""#;
    assert_eq!(lines, [STARTED, failed]);
}

/// The game announces a version that this updater must not read.
#[tokio::test]
async fn an_announcement_ends_the_maintenance_even_if_the_update_fails() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let settings = update_settings(&cdn.url, root.path());
    let maintenance = || Err(TargetError::Maintenance);
    let without_password = Ok(announced(&cdn.url, None));
    let announcements = vec![maintenance(), without_password, maintenance()];
    let lines = lines(async {
        run_updater(settings, announcements).await;
    })
    .await;
    let failed = r#"WARN sirius_master_pipeline::update::worker: Master update failed; keeping installed snapshot error_code="target_unavailable" stage="version""#;
    assert_eq!(lines, [STARTED, ENDED, failed, STARTED]);
}

/// The pass fails before it asks the game.
#[tokio::test]
async fn a_busy_writer_does_not_end_a_maintenance() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let (updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
        vec![Err(TargetError::Maintenance), Err(TargetError::Maintenance)],
    );
    let mut since = Vec::new();
    for busy in [false, true, false] {
        let writer = busy.then(|| WriterLock::acquire(root.path()).unwrap());
        updater.update_once().await.unwrap_err();
        drop(writer);
        let status = hub.update_status();
        assert_eq!(
            status["status"],
            ["maintenance", "failed"][usize::from(busy)]
        );
        since.push(status["maintenance_since"].clone());
    }
    assert!(since[0].is_string());
    assert_eq!(since, vec![since[0].clone(); 3]);
}

#[tokio::test]
async fn maintenance_that_begins_during_a_download_is_not_a_failure_either() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let (updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
        vec![Ok(with_password(&cdn.url)), Err(TargetError::Maintenance)],
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Maintenance)
    ));
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
    assert!(!root.path().join("CURRENT").exists());
    let status = hub.update_status();
    assert_eq!(status["status"], "maintenance");
    assert_eq!(status["consecutive_failures"], 0);
}
