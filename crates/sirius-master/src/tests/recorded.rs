//! A data directory of an earlier release.

use crate::{
    fixtures::{master_snapshot_directories, registry_fixture, retention_imports, retention_prune},
    history, published, store,
};
use sirius_core::{
    region::{Platform, Region},
    scope::Scope,
};
use sirius_testkit::{files::copy_tree, paths::workspace_root};

/// The recorded store has the files of 1.3.7 and begins with a snapshot in the format of 1.1.
#[test]
fn recorded_store_is_read_continued_and_pruned() {
    let recorded = |number: u32| format!("master-{number:032}");
    let scope = || Scope {
        region: Region::Jp,
        environment: "contract".into(),
        platform: Platform::Ios,
    };
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let source = workspace_root().join("tests/fixtures/contracts/master-store");
    copy_tree(&source, root);

    let current = store::read_current_in(root, Some("MasterCard"), Region::Jp).unwrap();
    assert_eq!(current.version, "1.3.0/0123456789abcdef0123456789abcdef");
    let before = history::committed_history(root, scope()).unwrap();
    let snapshots: Vec<_> = before.entries.iter().map(|e| e.snapshot.clone()).collect();
    assert_eq!(snapshots, [recorded(3), recorded(2), recorded(1)]);
    assert!(before.legacy_boundary && !before.retention_boundary);
    let manifests = || {
        snapshots
            .iter()
            .map(|snapshot| published::manifest(root, Some(snapshot), scope()).unwrap())
            .map(|manifest| (manifest.etag, manifest.bytes))
            .collect::<Vec<_>>()
    };
    let served = manifests();

    let (_input_root, input, _, _) = registry_fixture();
    let newest = retention_imports(&input, root, 1).remove(0).snapshot;
    let after = history::committed_history(root, scope()).unwrap();
    assert_eq!(after.head, newest);
    assert_eq!(
        serde_json::to_value(&after.entries[1..]).unwrap(),
        serde_json::to_value(&before.entries).unwrap()
    );
    assert_eq!(manifests(), served);

    // The oldest snapshot has no record of its time, so it is never removed.
    assert_eq!(retention_prune(root, 2), 1);
    let mut kept = vec![recorded(1), recorded(3), newest];
    kept.sort();
    assert_eq!(master_snapshot_directories(root), kept);
}
