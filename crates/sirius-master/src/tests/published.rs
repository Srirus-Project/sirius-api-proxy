//! Committed snapshots and their table index.

use crate::{
    error::MasterError,
    fixtures::{master_fixture, registry_fixture, registry_scope},
    import,
    manifest::Manifest,
    published::{self, PublishedManifest},
    store, tables,
};
use sirius_core::{digest::digest, region::Region};

#[test]
fn master_registry_indexes_raw_json_and_pins_old_snapshots_across_current_changes() {
    let (_root, input, output, first) = registry_fixture();
    let document = published::manifest(&output, None, registry_scope()).unwrap();
    let published: PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
    assert_eq!(published.snapshot, first.snapshot);
    // Independent Python hashlib/json(sort_keys=True, compact separators) vectors.
    assert_eq!(
        published.files[0].sha256,
        "7f991b00bf418634d0afd203936c3d9f49101a11be8818361d0c4e04c8b50be9"
    );
    assert_eq!(
        published.content_sha256,
        "bd6ee90cf8032681e2001c44c481dd3aa2165fb74318496d51c5fe3a39769a71"
    );
    let bytes = include_bytes!("../../../../tests/fixtures/master-synthetic.json");
    assert_eq!(published.files[0].size, bytes.len() as u64);
    assert_eq!(published.files[0].sha256, digest(bytes));
    let (_, decoder, _) = master_fixture();
    let second = import::import_directory(&input, &output, &decoder).unwrap();
    assert_ne!(first.snapshot, second.snapshot);
    let next = published::manifest(&output, None, registry_scope()).unwrap();
    let next_manifest: PublishedManifest = serde_json::from_slice(&next.bytes).unwrap();
    assert_eq!(published.content_sha256, next_manifest.content_sha256);
    assert_ne!(document.etag, next.etag);
    assert_eq!(
        published::manifest(&output, Some(&first.snapshot), registry_scope())
            .unwrap()
            .bytes,
        document.bytes
    );
    assert_eq!(
        published::table(
            &output,
            Region::Jp,
            &first.snapshot,
            "MasterFixture",
            &published.files[0].sha256
        )
        .unwrap()
        .bytes,
        bytes
    );
    let mut scope = registry_scope();
    scope.environment = "review".into();
    let other: PublishedManifest = serde_json::from_slice(
        &published::manifest(&output, Some(&first.snapshot), scope)
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_ne!(published.content_sha256, other.content_sha256);
    let mut source = published.source_manifest.clone();
    source.files[0].name = "MasterManifest.bin".into();
    assert!(Manifest::parse(&serde_json::to_vec(&source).unwrap()).is_err());
}

#[test]
fn master_registry_corruption_and_legacy_snapshots_have_explicit_integrity_behavior() {
    let (_root, _input, output, receipt) = registry_fixture();
    let path = output.join(&receipt.snapshot);
    let first: PublishedManifest = serde_json::from_slice(
        &published::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let hash = &first.files[0].sha256;
    std::fs::write(path.join("MasterFixture.json"), b"[]").unwrap();
    assert!(matches!(
        store::read_current(&output, Some("MasterFixture")),
        Err(MasterError::Integrity)
    ));
    assert!(published::table(
        &output,
        Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        hash
    )
    .is_err());
    std::fs::write(
        path.join("MasterFixture.json"),
        include_bytes!("../../../../tests/fixtures/master-synthetic.json"),
    )
    .unwrap();
    std::fs::write(path.join("tables.json"), b"{}").unwrap();
    assert!(published::manifest(&output, None, registry_scope()).is_err());
    // Missing indexes are the legacy 1.1 format; malformed existing indexes never use that fallback.
    std::fs::remove_file(path.join("tables.json")).unwrap();
    let legacy: PublishedManifest = serde_json::from_slice(
        &published::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    assert_eq!(first.content_sha256, legacy.content_sha256);
    assert!(!path.join("tables.json").exists());
    assert!(published::table(
        &output,
        Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        hash
    )
    .is_ok());
    std::fs::write(path.join("MasterFixture.json"), b"invalid JSON").unwrap();
    assert!(published::manifest(&output, None, registry_scope()).is_err());
    // The legacy inventory also validates UTF-8 inside strings, not just JSON structure.
    std::fs::write(path.join("MasterFixture.json"), b"{\"items\":\"\xff\"}").unwrap();
    assert!(matches!(
        published::manifest(&output, None, registry_scope()),
        Err(MasterError::Format)
    ));
}

#[cfg(unix)]
#[test]
fn master_registry_rejects_symbolic_links_and_unlisted_files() {
    let (root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let manifest: PublishedManifest = serde_json::from_slice(
        &published::manifest(&output, None, registry_scope())
            .unwrap()
            .bytes,
    )
    .unwrap();
    let outside = root.path().join("outside.json");
    std::fs::write(&outside, b"[]").unwrap();
    std::fs::remove_file(snapshot.join("MasterFixture.json")).unwrap();
    std::os::unix::fs::symlink(&outside, snapshot.join("MasterFixture.json")).unwrap();
    assert!(published::table(
        &output,
        Region::Jp,
        &receipt.snapshot,
        "MasterFixture",
        &manifest.files[0].sha256
    )
    .is_err());
    assert!(published::table(
        &output,
        Region::Jp,
        &receipt.snapshot,
        "receipt",
        &"0".repeat(64)
    )
    .is_err());
    assert!(published::manifest(&output, Some("../outside"), registry_scope()).is_err());
    std::os::unix::fs::symlink(&snapshot, output.join("master-link")).unwrap();
    assert!(published::manifest(&output, Some("master-link"), registry_scope()).is_err());
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    std::os::unix::fs::symlink(&outside, snapshot.join("tables.json")).unwrap();
    assert!(published::manifest(&output, None, registry_scope()).is_err());
}

#[test]
fn master_current_digest_matches_bytes_and_index_verification() {
    let (_root, _input, output, receipt) = registry_fixture();
    for table in [None, Some("MasterFixture")] {
        let document = store::read_current(&output, table).unwrap();
        assert_eq!(document.sha256, digest(&document.bytes));
    }
    let directory = output.join(&receipt.snapshot);
    let manifest =
        Manifest::parse(&std::fs::read(directory.join("MasterManifest.json")).unwrap()).unwrap();
    let bytes = include_bytes!("../../../../tests/fixtures/master-synthetic.json");
    let size = bytes.len() as u64;
    let hash = digest(bytes);
    let verify = |size: u64, hash: &str| {
        tables::verify_indexed_digest(&directory, &manifest, "MasterFixture", size, hash)
    };
    assert!(verify(size, &hash).is_ok());
    assert!(matches!(
        verify(size + 1, &hash),
        Err(MasterError::Integrity)
    ));
    assert!(matches!(
        verify(size, &"0".repeat(64)),
        Err(MasterError::Integrity)
    ));
    std::fs::remove_file(directory.join("tables.json")).unwrap();
    assert!(verify(size + 1, &"0".repeat(64)).is_ok());
}

/// Rewrites MasterFixture.json with `bytes` and makes tables.json list their length and digest.
fn rewrite_indexed_fixture(snapshot: &std::path::Path, bytes: &[u8]) {
    std::fs::write(snapshot.join("MasterFixture.json"), bytes).unwrap();
    let mut index: tables::Inventory =
        serde_json::from_slice(&std::fs::read(snapshot.join("tables.json")).unwrap()).unwrap();
    index.files = vec![tables::file("MasterFixture.json".into(), bytes)];
    std::fs::write(
        snapshot.join("tables.json"),
        serde_json::to_vec(&index).unwrap(),
    )
    .unwrap();
}

#[test]
fn master_registry_table_intact_trusts_index_only_for_unchanged_polls() {
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let hash = digest(include_bytes!(
        "../../../../tests/fixtures/master-synthetic.json"
    ));
    let read = |hash: &str| {
        published::table(
            &output,
            Region::Jp,
            &receipt.snapshot,
            "MasterFixture",
            hash,
        )
    };
    let intact = |hash: &str| {
        published::table_intact(
            &output,
            Region::Jp,
            &receipt.snapshot,
            "MasterFixture",
            hash,
        )
    };
    assert!(read(&hash).is_ok());
    assert!(intact(&hash));
    // Invalid UTF-8 inside a string, with an index that matches it.
    let invalid = b"{\"items\":\"\xff\"}";
    rewrite_indexed_fixture(&snapshot, invalid);
    let invalid_hash = digest(invalid);
    assert!(matches!(read(&invalid_hash), Err(MasterError::Format)));
    assert!(intact(&invalid_hash));
    assert!(!intact(&hash));
    // Bytes that no longer match the index are rejected by both.
    std::fs::write(snapshot.join("MasterFixture.json"), b"{\"items\":[]}").unwrap();
    let other = digest(b"{\"items\":[]}");
    assert!(matches!(read(&other), Err(MasterError::Integrity)));
    assert!(!intact(&other));
    std::fs::write(snapshot.join("MasterFixture.json"), invalid).unwrap();
    // Legacy unindexed snapshots are parsed again.
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    assert!(!intact(&invalid_hash));
    assert!(matches!(read(&invalid_hash), Err(MasterError::Format)));
}

#[test]
fn master_current_table_intact_mirrors_registry() {
    let (_root, _input, output, receipt) = registry_fixture();
    let snapshot = output.join(&receipt.snapshot);
    let intact = |table: &str, region: Region, version: &str| {
        store::current_table_intact(&output, table, region, version)
    };
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
    assert!(!intact("MasterFixture", Region::Jp, "other-version"));
    assert!(!intact("MasterFixture", Region::Hk, &receipt.version));
    assert!(!intact("Unlisted", Region::Jp, &receipt.version));
    let invalid = b"{\"items\":\"\xff\"}";
    rewrite_indexed_fixture(&snapshot, invalid);
    // The v1 current read already trusts the index; unchanged polls extend the same trust.
    assert!(store::read_current(&output, Some("MasterFixture")).is_ok());
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
    assert!(!intact("MasterFixture", Region::Jp, "other-version"));
    std::fs::write(snapshot.join("MasterFixture.json"), b"{\"items\":[]}").unwrap();
    assert!(matches!(
        store::read_current(&output, Some("MasterFixture")),
        Err(MasterError::Integrity)
    ));
    assert!(!intact("MasterFixture", Region::Jp, &receipt.version));
    std::fs::write(snapshot.join("MasterFixture.json"), invalid).unwrap();
    std::fs::remove_file(snapshot.join("tables.json")).unwrap();
    assert!(!intact("MasterFixture", Region::Jp, &receipt.version));
    std::fs::write(
        snapshot.join("MasterFixture.json"),
        include_bytes!("../../../../tests/fixtures/master-synthetic.json"),
    )
    .unwrap();
    assert!(intact("MasterFixture", Region::Jp, &receipt.version));
}
