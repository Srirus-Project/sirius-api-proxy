//! The updater with a game that exists only as its port: no client and no game server.

use crate::{
    config::Config,
    master_update::{MasterUpdater, UpdateError},
    region::Region,
    tests::support::{
        cdn_fixture, cdn_reply, global_master_config, master_fixture, publication_hub,
        remote_master_config, remote_master_manifest, Fixture,
    },
};
use futures::FutureExt;
use sirius_core::future::BoxFuture;
use sirius_master_pipeline::{
    hub::PublicationHub,
    target::{MasterTarget, MasterTargetSource, TargetError},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

type Announcement = Result<MasterTarget, TargetError>;

/// Makes these announcements, one for each question.
struct Script(Mutex<VecDeque<Announcement>>);
impl MasterTargetSource for Script {
    fn current(&self) -> BoxFuture<'_, Announcement> {
        let next = self.0.lock().unwrap().pop_front();
        Box::pin(async { next.expect("one question more than announcements") })
    }
}
fn updater(
    cfg: &Config,
    announcements: Vec<Announcement>,
) -> (Arc<MasterUpdater>, Arc<PublicationHub>) {
    let hub = publication_hub(cfg);
    let script = Box::new(Script(Mutex::new(announcements.into())));
    let updater = MasterUpdater::new(cfg.update_settings().unwrap(), script, hub.clone()).unwrap();
    (updater, hub)
}
/// The version that `cdn` has.
fn announced(cdn: &Fixture, password: Option<&str>) -> MasterTarget {
    MasterTarget {
        version: "master-fixture".into(),
        resource_version: Some("1.3.1".into()),
        root: cdn.url.clone(),
        password: password.map(Into::into),
    }
}
async fn cdn() -> Fixture {
    cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await
}

#[tokio::test]
async fn the_updater_installs_what_its_source_announces_and_wakes_the_publishers() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = announced(&cdn, Some("fixture-cdn-secret"));
    let (updater, hub) = updater(
        &remote_master_config(&cdn, root.path()),
        vec![Ok(target.clone()), Ok(target.clone()), Ok(target)],
    );
    let updated = updater.update_once().await.unwrap();
    assert_eq!(updated["action"], "updated");
    assert_eq!(updated["receipt"]["version"], "master-fixture");
    assert_eq!(updated["receipt"]["resource_version"], "1.3.1");
    assert!(hub.installed_for_git().now_or_never().is_some());
    // The installed version is announced again: nothing is loaded and nobody is woken.
    assert_eq!(updater.update_once().await.unwrap()["action"], "unchanged");
    assert!(hub.installed_for_git().now_or_never().is_none());
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
}

/// Maintenance has an error of its own. Who reads the status document sees the text of before.
#[tokio::test]
async fn maintenance_is_told_apart_but_the_status_text_stays() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let (updater, hub) = updater(
        &remote_master_config(&cdn, root.path()),
        vec![
            Err(TargetError::Maintenance),
            Err(TargetError::Unavailable),
            // Announced, but without a password for its CDN.
            Ok(announced(&cdn, None)),
        ],
    );
    for maintenance in [true, false, false] {
        let error = updater.update_once().await.unwrap_err();
        assert_eq!(matches!(error, UpdateError::Maintenance), maintenance);
        assert_eq!(matches!(error, UpdateError::Target), !maintenance);
        let status = hub.update_status();
        assert_eq!(status["status"], "failed");
        assert_eq!(
            status["error"],
            "Master version or approved CDN credential is unavailable"
        );
    }
    assert!(cdn.received.lock().unwrap().is_empty());
    assert!(hub.installed_for_notices().now_or_never().is_none());
}

#[tokio::test]
async fn an_anonymous_updater_takes_nothing_but_the_configured_root() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = announced(&cdn, None);
    let elsewhere = MasterTarget {
        root: "https://elsewhere.example".into(),
        ..target.clone()
    };
    let (updater, _) = updater(
        &global_master_config(Region::En, &cdn.url, root.path()),
        vec![
            Ok(elsewhere),
            Ok(announced(&cdn, Some("unexpected-password"))),
            Ok(target.clone()),
            Ok(target),
        ],
    );
    for _ in 0..2 {
        assert!(matches!(
            updater.update_once().await,
            Err(UpdateError::Target)
        ));
    }
    assert!(cdn.received.lock().unwrap().is_empty());
    assert_eq!(updater.update_once().await.unwrap()["action"], "updated");
    for (_, headers, _) in cdn.received.lock().unwrap().iter() {
        assert!(!headers.contains_key("authorization"));
    }
}

#[tokio::test]
async fn an_announcement_that_changes_during_the_download_is_not_installed() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = announced(&cdn, Some("fixture-cdn-secret"));
    let newer = MasterTarget {
        resource_version: Some("1.3.2".into()),
        ..target.clone()
    };
    let (updater, hub) = updater(
        &remote_master_config(&cdn, root.path()),
        vec![Ok(target), Ok(newer)],
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Changed)
    ));
    assert!(!root.path().join("CURRENT").exists());
    assert!(hub.installed_for_git().now_or_never().is_none());
}
