//! What the updater does with the announcements of its source.

use super::support::{
    announced, anonymous_update_settings, cdn, update_settings, updater, with_password,
};
use crate::{target::MasterTarget, update::UpdateError};
use futures::FutureExt;

#[tokio::test]
async fn the_updater_installs_what_its_source_announces_and_wakes_the_publishers() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = MasterTarget {
        resource_version: Some("1.3.1".into()),
        ..with_password(&cdn.url)
    };
    let (updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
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

#[tokio::test]
async fn an_anonymous_updater_takes_nothing_but_the_configured_root() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn().await;
    let target = announced(&cdn.url, None);
    let elsewhere = MasterTarget {
        root: "https://elsewhere.example".into(),
        ..target.clone()
    };
    let (updater, _) = updater(
        anonymous_update_settings(&cdn.url, root.path()),
        vec![
            Ok(elsewhere),
            Ok(announced(&cdn.url, Some("unexpected-password"))),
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
    let target = MasterTarget {
        resource_version: Some("1.3.1".into()),
        ..with_password(&cdn.url)
    };
    let newer = MasterTarget {
        resource_version: Some("1.3.2".into()),
        ..target.clone()
    };
    let (updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
        vec![Ok(target), Ok(newer)],
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Changed)
    ));
    assert!(!root.path().join("CURRENT").exists());
    assert!(hub.installed_for_git().now_or_never().is_none());
}
