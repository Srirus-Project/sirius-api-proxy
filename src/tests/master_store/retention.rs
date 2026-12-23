//! Pruning of old snapshots.

use crate::tests::support::{
    history_snapshots, master_snapshot_directories, registry_fixture, registry_scope,
    retention_chain, retention_imports, retention_prune,
};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn retention_keeps_newest_snapshots_along_committed_chain() {
    use crate::master_registry as registry;
    let (_root, _input, output, chain) = retention_chain(5);
    let pointer = std::fs::read(output.join("CURRENT")).unwrap();
    assert_eq!(retention_prune(&output, 2), 3);
    let mut kept = vec![chain[3].clone(), chain[4].clone()];
    kept.sort();
    assert_eq!(master_snapshot_directories(&output), kept);
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[3].as_str())
    );
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), pointer);
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    assert!(history.retention_boundary && !history.legacy_boundary);
    assert!(!history.has_more && history.next_before.is_none());
    assert_eq!(
        serde_json::to_value(&history).unwrap()["retention_boundary"],
        true
    );
    // CURRENT still reads normally.
    assert!(crate::master::read_current(&output, Some("MasterFixture")).is_ok());
}

#[test]
fn retention_leaves_staging_orphans_and_legacy_untouched() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, legacy) = registry_fixture();
    // The oldest snapshot predates publication records.
    std::fs::remove_file(output.join(&legacy.snapshot).join("publication.json")).unwrap();
    let chain = retention_imports(&input, &output, 4);
    let orphan = retention_imports(&input, &output, 1).remove(0);
    std::fs::write(output.join("CURRENT"), &chain[3].snapshot).unwrap();
    for name in [".master-stage-x", ".master-sync-x", ".master-download-x"] {
        std::fs::create_dir(output.join(name)).unwrap();
    }
    assert_eq!(retention_prune(&output, 2), 2);
    for name in [
        ".master-stage-x",
        ".master-sync-x",
        ".master-download-x",
        legacy.snapshot.as_str(),
        orphan.snapshot.as_str(),
        chain[2].snapshot.as_str(),
        chain[3].snapshot.as_str(),
    ] {
        assert!(output.join(name).is_dir(), "{name}");
    }
    for pruned in &chain[..2] {
        assert!(!output.join(&pruned.snapshot).exists());
    }
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history.entries.len(), 2);
    assert!(history.retention_boundary && !history.legacy_boundary);
    // A chain that reaches a legacy snapshot inside the window prunes nothing.
    let (_root, input, output, legacy) = registry_fixture();
    std::fs::remove_file(output.join(&legacy.snapshot).join("publication.json")).unwrap();
    retention_imports(&input, &output, 2);
    for keep in [3, 5] {
        assert_eq!(retention_prune(&output, keep), 0);
    }
    assert_eq!(master_snapshot_directories(&output).len(), 3);
    assert!(!output.join("retention.json").exists());
    // Without a committed CURRENT there is nothing to prune.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(retention_prune(empty.path(), 2), 0);
    let writer = master::WriterLock::acquire(empty.path()).unwrap();
    for keep in [0, 1, 10_001] {
        assert!(registry::prune(&writer, empty.path(), keep).is_err());
    }
}

#[test]
fn retention_crash_after_boundary_before_delete_is_readable() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(5);
    let hashes = registry::history(&output, registry_scope(), 100)
        .unwrap()
        .entries
        .iter()
        .map(|e| (e.snapshot.clone(), e.content_sha256.clone()))
        .collect::<BTreeMap<_, _>>();
    // An interrupted keep=2 pass: boundary durable, only the oldest candidate removed, and a
    // renamed directory whose removal never finished.
    std::fs::write(
        output.join("retention.json"),
        serde_json::to_vec(&json!({"schema_version":1,"boundary":chain[3]})).unwrap(),
    )
    .unwrap();
    std::fs::rename(output.join(&chain[0]), output.join(".master-pruned-x")).unwrap();
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    assert!(history.retention_boundary);
    let committed = registry::committed_history(&output, registry_scope()).unwrap();
    assert_eq!(committed.entries.len(), 2);
    assert!(registry::manifest_by_hash(&output, registry_scope(), &hashes[&chain[3]]).is_ok());
    // Candidates still on disk are beyond the boundary and no longer addressable.
    assert!(matches!(
        registry::manifest_by_hash(&output, registry_scope(), &hashes[&chain[2]]),
        Err(MasterError::NotFound)
    ));
    assert_eq!(retention_prune(&output, 2), 2);
    assert!(output.join(".master-pruned-x").is_dir());
    let mut kept = vec![chain[3].clone(), chain[4].clone()];
    kept.sort();
    assert_eq!(master_snapshot_directories(&output), kept);
    // Malformed records fail explicitly instead of widening or narrowing history.
    for record in [
        json!({"schema_version":1,"boundary":"../escape"}),
        json!({"schema_version":2,"boundary":chain[3]}),
        json!({"schema_version":1,"boundary":chain[3],"extra":1}),
    ] {
        std::fs::write(
            output.join("retention.json"),
            serde_json::to_vec(&record).unwrap(),
        )
        .unwrap();
        assert!(matches!(
            registry::history(&output, registry_scope(), 100),
            Err(MasterError::Format)
        ));
    }
}

#[test]
fn retention_budget_spreads_large_backlog() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(8);
    let writer = master::WriterLock::acquire(&output).unwrap();
    for pass in 0..3 {
        assert_eq!(registry::prune_within(&writer, &output, 2, 2).unwrap(), 2);
        // Oldest first: the remaining candidates stay contiguous behind the boundary.
        for (index, snapshot) in chain.iter().enumerate() {
            assert_eq!(
                output.join(snapshot).exists(),
                index >= 2 * (pass + 1),
                "{pass} {index}"
            );
        }
        let history = registry::history(&output, registry_scope(), 100).unwrap();
        assert_eq!(history_snapshots(&history), [&chain[7], &chain[6]]);
        assert!(history.retention_boundary);
    }
    assert_eq!(registry::prune_within(&writer, &output, 2, 2).unwrap(), 0);
}

#[test]
fn retention_keep_increase_does_not_move_boundary_back() {
    use crate::{master, master_registry as registry};
    let (_root, input, output, chain) = retention_chain(5);
    let writer = master::WriterLock::acquire(&output).unwrap();
    assert_eq!(registry::prune_within(&writer, &output, 2, 1).unwrap(), 1);
    let record = std::fs::read(output.join("retention.json")).unwrap();
    assert_eq!(registry::prune(&writer, &output, 5).unwrap(), 2);
    assert_eq!(
        std::fs::read(output.join("retention.json")).unwrap(),
        record
    );
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[3].as_str())
    );
    assert_eq!(master_snapshot_directories(&output).len(), 2);
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history_snapshots(&history), [&chain[4], &chain[3]]);
    // New publications move the boundary forward again.
    drop(writer);
    let newer = retention_imports(&input, &output, 1).remove(0);
    assert_eq!(retention_prune(&output, 2), 1);
    assert_eq!(
        registry::retention_boundary(&output).unwrap().as_deref(),
        Some(chain[4].as_str())
    );
    let history = registry::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(
        history_snapshots(&history),
        [newer.snapshot.as_str(), chain[4].as_str()]
    );
}

#[test]
fn retention_reader_recovers_from_concurrent_prune() {
    use crate::{master::MasterError, master_registry as registry};
    let (_root, _input, output, chain) = retention_chain(5);
    let hashes = registry::history(&output, registry_scope(), 100)
        .unwrap()
        .entries
        .iter()
        .map(|e| (e.snapshot.clone(), e.content_sha256.clone()))
        .collect::<BTreeMap<_, _>>();
    // A pass named C and renamed older directories away after the reader read no boundary.
    std::fs::write(
        output.join("retention.json"),
        serde_json::to_vec(&json!({"schema_version":1,"boundary":chain[2]})).unwrap(),
    )
    .unwrap();
    for snapshot in &chain[..2] {
        std::fs::rename(
            output.join(snapshot),
            output.join(format!(".master-pruned-{snapshot}")),
        )
        .unwrap();
    }
    let history =
        registry::history_page_with_boundary(&output, registry_scope(), 100, None, None).unwrap();
    assert_eq!(
        history_snapshots(&history),
        [&chain[4], &chain[3], &chain[2]]
    );
    assert!(history.retention_boundary && !history.has_more);
    let page =
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[3]), None)
            .unwrap();
    assert_eq!(history_snapshots(&page), [&chain[2]]);
    let at =
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[2]), None)
            .unwrap();
    assert!(at.entries.is_empty() && at.retention_boundary);
    assert!(matches!(
        registry::history_page_with_boundary(&output, registry_scope(), 100, Some(&chain[1]), None),
        Err(MasterError::NotFound)
    ));
    assert!(matches!(
        registry::manifest_by_hash_with_boundary(
            &output,
            registry_scope(),
            &hashes[&chain[0]],
            None
        ),
        Err(MasterError::NotFound)
    ));
    assert!(registry::manifest_by_hash_with_boundary(
        &output,
        registry_scope(),
        &hashes[&chain[2]],
        None
    )
    .is_ok());
    // A missing directory without boundary evidence is never presented as retention.
    std::fs::remove_file(output.join("retention.json")).unwrap();
    assert!(registry::history(&output, registry_scope(), 100).is_err());
    assert!(registry::committed_history(&output, registry_scope()).is_err());
}

#[cfg(unix)]
#[test]
fn retention_refuses_symlinked_predecessor() {
    use crate::{master, master_registry as registry};
    let (root, _input, output, chain) = retention_chain(5);
    let elsewhere = root.path().join("elsewhere");
    std::fs::rename(output.join(&chain[1]), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, output.join(&chain[1])).unwrap();
    let writer = master::WriterLock::acquire(&output).unwrap();
    assert!(registry::prune(&writer, &output, 2).is_err());
    assert!(elsewhere.join("publication.json").is_file());
    for snapshot in [&chain[0], &chain[2], &chain[3], &chain[4]] {
        assert!(output.join(snapshot).is_dir());
    }
    assert!(!output.join("retention.json").exists());
    assert!(crate::master::read_current(&output, Some("MasterFixture")).is_ok());
}

#[tokio::test]
async fn retention_skips_when_writer_busy() {
    use crate::{master, master_registry as registry};
    let (_root, _input, output, _) = retention_chain(4);
    let keep = Some(registry::Retention { keep_snapshots: 2 });
    let busy = master::WriterLock::acquire(&output).unwrap();
    assert_eq!(registry::retain(&output, keep).await, None);
    assert_eq!(master_snapshot_directories(&output).len(), 4);
    drop(busy);
    assert_eq!(registry::retain(&output, None).await, None);
    assert_eq!(master_snapshot_directories(&output).len(), 4);
    assert_eq!(registry::retain(&output, keep).await, Some(2));
    assert_eq!(master_snapshot_directories(&output).len(), 2);
}
