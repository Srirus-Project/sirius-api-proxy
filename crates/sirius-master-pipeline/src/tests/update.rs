//! Deadline, repair and pruning of the updater.

use super::support::{update_settings, updater, with_password};
use crate::update::{MasterUpdater, UpdateError};
use serde_json::Value;
use sirius_master::{
    fixtures::{
        import_directory, master_fixture, master_snapshot_directories, remote_master_manifest,
    },
    retention::Retention,
    store::{read_current, WriterLock},
};
use sirius_testkit::cdn::{cdn_fixture, cdn_reply};
use std::time::Duration;

#[tokio::test]
async fn remote_master_deadline_releases_writer_and_never_publishes() {
    let root = tempfile::tempdir().unwrap();
    let mut delayed = cdn_reply(remote_master_manifest());
    delayed.delay = Duration::from_secs(1);
    let cdn = cdn_fixture(vec![delayed]).await;
    let (mut updater, hub) = updater(
        update_settings(&cdn.url, root.path()),
        vec![Ok(with_password(&cdn.url))],
    );
    MasterUpdater::test_timing(
        &mut updater,
        Duration::from_millis(100),
        Duration::from_secs(60),
    );
    assert!(matches!(
        updater.update_once().await,
        Err(UpdateError::Timeout)
    ));
    assert!(!root.path().join("CURRENT").exists());
    assert_eq!(hub.update_status()["status"], "failed");
    assert!(WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn remote_master_repairs_missing_table_in_matching_version() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (_, decoder, bytes) = master_fixture();
    std::fs::write(
        input.path().join("MasterManifest.json"),
        remote_master_manifest(),
    )
    .unwrap();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let original = import_directory(input.path(), root.path(), &decoder).unwrap();
    std::fs::remove_file(
        root.path()
            .join(&original.snapshot)
            .join("MasterFixture.json"),
    )
    .unwrap();
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(bytes.to_vec()),
    ])
    .await;
    let target = with_password(&cdn.url);
    let (updater, _) = updater(
        update_settings(&cdn.url, root.path()),
        vec![Ok(target.clone()), Ok(target)],
    );
    let result = updater.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_ne!(result["receipt"]["snapshot"], original.snapshot);
    let status = read_current(root.path(), None).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&status.bytes).unwrap()["source"],
        "remote"
    );
    assert_eq!(
        read_current(root.path(), Some("MasterFixture"))
            .unwrap()
            .bytes,
        include_bytes!("../../../../tests/fixtures/master-synthetic.json")
    );
}

#[tokio::test]
async fn master_updater_prunes_after_settled_result_including_unchanged_cycles() {
    let root = tempfile::tempdir().unwrap();
    let input = tempfile::tempdir().unwrap();
    let (mut manifest, decoder, bytes) = master_fixture();
    std::fs::write(input.path().join("MasterFixture.bin"), bytes).unwrap();
    let mut install = |version: &str| {
        manifest.version = version.into();
        std::fs::write(
            input.path().join("MasterManifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        import_directory(input.path(), root.path(), &decoder).unwrap();
    };
    install("fixture-v1");
    install("fixture-v2");
    let cdn = cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await;
    let target = with_password(&cdn.url);
    let mut settings = update_settings(&cdn.url, root.path());
    settings.retention = Some(Retention { keep_snapshots: 2 });
    let (pruning, hub) = updater(
        settings,
        vec![Ok(target.clone()), Ok(target.clone()), Ok(target.clone())],
    );
    let result = pruning.update_once().await.unwrap();
    assert_eq!(result["action"], "updated");
    assert_eq!(result["pruned_snapshots"], 1);
    let status = hub.update_status();
    assert_eq!(status["status"], "ready");
    assert_eq!(status["result"]["pruned_snapshots"], 1);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Identical content installed locally twice more: an unchanged cycle converges too.
    install("master-fixture");
    install("master-fixture");
    let result = pruning.update_once().await.unwrap();
    assert_eq!(result["action"], "unchanged");
    assert_eq!(result["pruned_snapshots"], 2);
    assert_eq!(master_snapshot_directories(root.path()).len(), 2);
    // Without retention the result shape is that of 1.2.x.
    let (plain, plain_hub) = updater(update_settings(&cdn.url, root.path()), vec![Ok(target)]);
    let result = plain.update_once().await.unwrap();
    assert_eq!(result["action"], "unchanged");
    assert!(result.get("pruned_snapshots").is_none());
    assert_eq!(plain_hub.update_status()["status"], "ready");
}
