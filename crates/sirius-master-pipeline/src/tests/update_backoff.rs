//! A version that keeps failing. The clock is a number of minutes that each test chooses.

use super::support::{run_updater, update_settings, updater, with_password, Announcement};
use crate::{
    hub::PublicationHub,
    target::{MasterTarget, TargetError},
    update::{Backoff, MasterUpdater, UpdateError},
};
use serde_json::{json, Value};
use sirius_master::fixtures::{master_fixture, remote_master_manifest};
use sirius_testkit::{
    capture::lines,
    cdn::{cdn_fixture, cdn_reply},
    game_server::{Fixture, Reply},
};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(300);

fn refusal(status: u16) -> Reply {
    let mut reply = cdn_reply(vec![]);
    reply.http_status = status;
    reply
}
/// The two answers of a CDN that has the version of [`with_password`].
fn healthy() -> Vec<Reply> {
    vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ]
}

/// The passes of one worker, each at the minute that the test says.
struct Passes {
    updater: Arc<MasterUpdater>,
    hub: Arc<PublicationHub>,
    cdn: Fixture,
    backoff: Backoff,
    start: Instant,
}
impl Passes {
    async fn new(
        directory: &Path,
        replies: Vec<Reply>,
        announcements: impl FnOnce(MasterTarget) -> Vec<Announcement>,
    ) -> Self {
        let cdn = cdn_fixture(replies).await;
        let mut settings = update_settings(&cdn.url, directory);
        settings.policy.network.attempts = 1;
        let (updater, hub) = updater(settings, announcements(with_password(&cdn.url)));
        Self {
            updater,
            hub,
            cdn,
            backoff: Backoff::new(INTERVAL),
            start: Instant::now(),
        }
    }
    /// One pass and how many requests the CDN has got by then.
    async fn at(&mut self, minute: u64) -> (Result<Value, UpdateError>, usize) {
        let now = self.start + Duration::from_secs(60 * minute);
        let result = self.updater.check(&mut self.backoff, now).await;
        let requests = self.cdn.received.lock().unwrap().len();
        let result = result.map(|done| json!(done));
        (result.map_err(|failure| failure.error), requests)
    }
    fn status(&self) -> Value {
        self.hub.update_status()
    }
}

#[tokio::test]
async fn a_version_that_keeps_failing_waits_while_the_game_is_still_asked() {
    let root = tempfile::tempdir().unwrap();
    let mut replies = vec![refusal(404), refusal(404)];
    replies.extend(healthy());
    let mut passes = Passes::new(root.path(), replies, |target| {
        let missing = MasterTarget {
            version: "missing".into(),
            ..target.clone()
        };
        vec![
            Ok(missing.clone()),
            Ok(missing.clone()),
            Ok(missing),
            // The next version is tried in the first pass that sees it, and installed.
            Ok(target.clone()),
            Ok(target),
        ]
    })
    .await;
    assert!(matches!(
        passes.at(0).await,
        (Err(UpdateError::Http(404)), 1)
    ));
    assert!(passes.status().get("retry_at").is_none());
    // The second failure in a row: twice the interval from now on.
    assert!(matches!(
        passes.at(5).await,
        (Err(UpdateError::Http(404)), 2)
    ));
    let failed = passes.status();
    let time = |document: &Value, key: &str| {
        let text = document[key].as_str().unwrap();
        chrono::DateTime::parse_from_rfc3339(text).unwrap()
    };
    let wait = time(&failed, "retry_at") - time(&failed, "started_at");
    assert_eq!(wait, chrono::TimeDelta::minutes(10));
    assert_eq!(failed["consecutive_failures"], 2);

    assert!(matches!(passes.at(10).await, (Err(UpdateError::Held), 2)));
    let held = passes.status();
    assert_eq!(held["status"], "failed");
    assert_eq!(
        held["error"],
        "Master version failed repeatedly; its next attempt waits"
    );
    // Nothing was tried, so nothing failed. What went wrong is still there.
    assert_eq!(held["consecutive_failures"], 2);
    assert_eq!(held["last_error"], failed["last_error"]);
    assert_eq!(held["last_error"]["code"], "http_status");
    assert_eq!(held["last_checked_at"], held["completed_at"]);
    let wait = time(&held, "retry_at") - time(&held, "started_at");
    assert_eq!(wait, chrono::TimeDelta::minutes(5));

    let (result, requests) = passes.at(11).await;
    assert_eq!(result.unwrap()["action"], "updated");
    assert_eq!(requests, 4);
    let updated = passes.status();
    assert_eq!(updated["consecutive_failures"], 0);
    assert!(updated.get("retry_at").is_none());
}

#[tokio::test]
async fn the_same_version_is_tried_again_after_its_wait_and_at_another_address() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = cdn_fixture(vec![refusal(404)]).await;
    let mut replies = vec![refusal(404), refusal(404), refusal(404)];
    replies.extend(healthy());
    let address = elsewhere.url.clone();
    let mut passes = Passes::new(root.path(), replies, |target| {
        let mut announcements = vec![Ok(target.clone()); 5];
        let moved = MasterTarget {
            root: address,
            ..target.clone()
        };
        announcements.extend([Ok(moved), Ok(target.clone()), Ok(target)]);
        announcements
    })
    .await;
    for (minute, held, requests) in [
        (0, false, 1),
        (5, false, 2),
        (10, true, 2),
        // Twice the interval after the second attempt; the next wait is four intervals.
        (15, false, 3),
        (30, true, 3),
    ] {
        let (result, seen) = passes.at(minute).await;
        assert_eq!(matches!(result, Err(UpdateError::Held)), held, "{minute}");
        assert_eq!(seen, requests, "{minute}");
    }
    assert!(matches!(
        passes.at(31).await,
        (Err(UpdateError::Http(404)), 3)
    ));
    assert_eq!(elsewhere.received.lock().unwrap().len(), 1);
    // Back at the first address: the failures there are forgotten.
    let (result, requests) = passes.at(32).await;
    assert_eq!(result.unwrap()["action"], "updated");
    assert_eq!(requests, 5);
}

#[tokio::test]
async fn only_failures_of_the_version_itself_prolong_its_wait() {
    let root = tempfile::tempdir().unwrap();
    let changed = |bytes: &[u8]| {
        let mut manifest = String::from_utf8(remote_master_manifest()).unwrap();
        manifest = manifest.replace("master-fixture", std::str::from_utf8(bytes).unwrap());
        cdn_reply(manifest.into_bytes())
    };
    // Two in a row of each: the second one is what a failure of the version would wait after.
    let mut replies = vec![
        refusal(503),
        refusal(503),
        refusal(429),
        refusal(429),
        // The CDN is behind the game.
        changed(b"older"),
        changed(b"older"),
    ];
    for _ in 0..3 {
        replies.extend(healthy());
    }
    let mut passes = Passes::new(root.path(), replies, |target| {
        let changed = MasterTarget {
            version: "newer".into(),
            ..target.clone()
        };
        let mut announcements = vec![Ok(target.clone()); 6];
        announcements.extend([
            Err(TargetError::Maintenance),
            Err(TargetError::Maintenance),
            Err(TargetError::Unavailable),
            Err(TargetError::Unavailable),
            // The game changes its mind during the download.
            Ok(target.clone()),
            Ok(changed.clone()),
            Ok(target.clone()),
            Ok(changed),
            Ok(target.clone()),
            Ok(target),
        ]);
        announcements
    })
    .await;
    // How often the CDN has been asked after each pass.
    let asked = [1, 2, 3, 4, 5, 6, 6, 6, 6, 6, 8, 10];
    for (minute, asked) in (0..).zip(asked) {
        let (result, requests) = passes.at(minute).await;
        assert!(
            !matches!(result, Ok(_) | Err(UpdateError::Held)),
            "{minute}"
        );
        assert_eq!(requests, asked, "{minute}");
        assert!(passes.status().get("retry_at").is_none(), "{minute}");
    }
    let (result, requests) = passes.at(12).await;
    assert_eq!(result.unwrap()["action"], "updated");
    assert_eq!(requests, 12);
}

#[tokio::test]
async fn a_success_starts_the_count_again() {
    let root = tempfile::tempdir().unwrap();
    let mut replies = vec![refusal(404)];
    replies.extend(healthy());
    replies.extend([refusal(404), refusal(404)]);
    let mut passes = Passes::new(root.path(), replies, |target| vec![Ok(target); 5]).await;
    assert!(passes.at(0).await.0.is_err());
    assert_eq!(passes.at(5).await.0.unwrap()["action"], "updated");
    // Somebody removed the snapshot, so the same version is loaded once more.
    std::fs::remove_file(root.path().join("CURRENT")).unwrap();
    assert!(matches!(
        passes.at(10).await,
        (Err(UpdateError::Http(404)), 4)
    ));
    assert!(matches!(
        passes.at(11).await,
        (Err(UpdateError::Http(404)), 5)
    ));
    assert!(passes.status()["retry_at"].is_string());
}

#[tokio::test]
async fn a_one_shot_update_never_waits() {
    let root = tempfile::tempdir().unwrap();
    let replies = vec![refusal(404); 4];
    let mut passes = Passes::new(root.path(), replies, |target| vec![Ok(target); 4]).await;
    for requests in 1..=3 {
        assert!(matches!(
            passes.updater.update_once().await,
            Err(UpdateError::Http(404))
        ));
        assert_eq!(passes.cdn.received.lock().unwrap().len(), requests);
        assert_eq!(passes.status().get("retry_at"), None);
    }
    assert_eq!(passes.status()["consecutive_failures"], json!(3));
    // Nor does it count for the worker.
    assert!(matches!(
        passes.at(0).await,
        (Err(UpdateError::Http(404)), 4)
    ));
    assert_eq!(passes.status().get("retry_at"), None);
}

#[tokio::test]
async fn the_log_says_how_long_a_version_waits() {
    const FAILED: &str = r#"WARN sirius_master_pipeline::update::worker: Master update failed; keeping installed snapshot error_code="http_status" stage="manifest" status=404"#;
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![refusal(404), refusal(404)]).await;
    let settings = update_settings(&cdn.url, root.path());
    let announcements = vec![Ok(with_password(&cdn.url)); 2];
    let lines = lines(async {
        run_updater(settings, announcements).await;
    })
    .await;
    // The interval of this worker is a millisecond.
    assert_eq!(lines, [FAILED.into(), format!("{FAILED} cooldown_ms=2")]);
}
