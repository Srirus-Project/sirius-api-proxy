//! The chain of committed installations.

use crate::{
    fixtures::{master_fixture, registry_fixture, registry_scope},
    history, import,
};
use serde_json::{json, Value};

#[test]
fn master_publication_history_follows_committed_chain_and_retains_reimports() {
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let second = import::import_directory(&input, &output, &decoder).unwrap();
    let orphan = import::import_directory(&input, &output, &decoder).unwrap();
    // Model a directory retained after a failed CURRENT switch: existence alone
    // must not turn it into a committed history entry.
    std::fs::write(output.join("CURRENT"), &second.snapshot).unwrap();
    let history = history::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(history.head, second.snapshot);
    assert_eq!(history.entries.len(), 2);
    assert_eq!(history.entries[0].snapshot, second.snapshot);
    assert_eq!(history.entries[1].snapshot, first.snapshot);
    assert!(history
        .entries
        .iter()
        .all(|entry| entry.snapshot != orphan.snapshot));
    assert_eq!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert!(history
        .entries
        .iter()
        .all(|entry| entry.published_at.is_some() && entry.file_count == 1));
    assert!(!history.has_more);
    assert!(!history.legacy_boundary);
    let bounded = history::history(&output, registry_scope(), 1).unwrap();
    assert_eq!(bounded.entries.len(), 1);
    assert!(bounded.has_more);
    assert!(history::history(&output, registry_scope(), 0).is_err());
    assert!(history::history(&output, registry_scope(), 101).is_err());
    let mut source: Value =
        serde_json::from_slice(&std::fs::read(input.join("MasterManifest.json")).unwrap()).unwrap();
    source["version"] = json!("history-v2");
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&source).unwrap(),
    )
    .unwrap();
    let third = import::import_directory(&input, &output, &decoder).unwrap();
    let history = history::history(&output, registry_scope(), 100).unwrap();
    assert_ne!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert_ne!(
        history.entries[0].content_sha256,
        history.entries[1].content_sha256
    );
    assert_eq!(
        history
            .entries
            .iter()
            .map(|entry| entry.snapshot.as_str())
            .collect::<Vec<_>>(),
        vec![
            third.snapshot.as_str(),
            second.snapshot.as_str(),
            first.snapshot.as_str()
        ]
    );
    // Historical time is unknown for legacy snapshots; do not infer it from mtimes.
    std::fs::remove_file(output.join(&second.snapshot).join("publication.json")).unwrap();
    let legacy = history::history(&output, registry_scope(), 100).unwrap();
    assert_eq!(legacy.entries.len(), 2);
    assert!(legacy.legacy_boundary);
    assert!(!legacy.has_more);
    assert!(legacy.entries[1].published_at.is_none());
}

#[test]
fn master_publication_history_rejects_corruption_cycles_and_unsafe_predecessors() {
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let publication_path = output.join(&first.snapshot).join("publication.json");
    let original = std::fs::read(&publication_path).unwrap();
    for previous in [first.snapshot.as_str(), "../escape", "master-missing"] {
        let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
        record["previous_snapshot"] = json!(previous);
        std::fs::write(&publication_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(history::history(&output, registry_scope(), 100).is_err());
    }
    std::fs::write(&publication_path, b"{}").unwrap();
    assert!(history::history(&output, registry_scope(), 100).is_err());
    std::fs::write(&publication_path, &original).unwrap();
    #[cfg(unix)]
    {
        std::fs::remove_file(&publication_path).unwrap();
        std::os::unix::fs::symlink(
            output.join(&first.snapshot).join("receipt.json"),
            &publication_path,
        )
        .unwrap();
        assert!(history::history(&output, registry_scope(), 100).is_err());
        std::fs::remove_file(&publication_path).unwrap();
        std::fs::write(&publication_path, &original).unwrap();
    }
    // Invalid existing CURRENT cannot silently create a new history root.
    std::fs::write(output.join("CURRENT"), b"../escape").unwrap();
    assert!(import::import_directory(&input, &output, &decoder).is_err());
    assert_eq!(std::fs::read(output.join("CURRENT")).unwrap(), b"../escape");
    assert_eq!(
        std::fs::read_dir(&output)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("master-"))
            .count(),
        1
    );
}

#[test]
fn master_history_pagination_reads_more_than_one_hundred_installations_without_gaps() {
    let (_root, input, output, first) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let mut expected = vec![first.snapshot];
    for _ in 0..104 {
        expected.push(
            import::import_directory(&input, &output, &decoder)
                .unwrap()
                .snapshot,
        );
    }
    expected.reverse();
    let mut before = None;
    let mut actual = Vec::new();
    for page_index in 0..3 {
        let page = history::history_page(&output, registry_scope(), 37, before.as_deref()).unwrap();
        assert_eq!(page.head, expected[0]);
        assert_eq!(page.has_more, page_index < 2);
        assert!(!page.legacy_boundary);
        before = page.next_before;
        actual.extend(page.entries.into_iter().map(|entry| entry.snapshot));
    }
    assert!(before.is_none());
    assert_eq!(actual, expected);
}

/// The same rule decides over cursors, predecessors, CURRENT and the names in published manifests.
#[test]
fn master_snapshot_names_are_single_path_components() {
    let longest = format!("master-{}", "0".repeat(121));
    for name in ["master-0f", "master-a_b", longest.as_str()] {
        assert!(history::valid_history_cursor(name), "{name}");
    }
    let too_long = format!("{longest}0");
    for name in [
        "",
        "0f",
        "Master-0f",
        "master-../x",
        "master-a/b",
        "master-a.b",
        &too_long,
    ] {
        assert!(!history::valid_history_cursor(name), "{name}");
    }
}
