//! Published manifests and the files of an installed snapshot, byte for byte.

use crate::{
    chain::Publication,
    fixtures::contract_scope,
    manifest::Manifest,
    published::{self, PublishedManifest},
    snapshot::ImportReceipt,
    tables::Inventory,
};
use sirius_core::{region::Region, scope::Scope};
use sirius_testkit::contracts::{
    directory, master_store, rejects_unknown_fields, round_trip, samples, vector,
};

const PUBLISHED: &str = "published-manifests.jsonl";

/// Newest first: with an asset version and `releaseVersion`, without both, and a snapshot from
/// before the index. The last two samples are the newest with one of the two fields each.
#[test]
fn published_manifests_keep_their_bytes_with_and_without_provenance() {
    let samples = samples(PUBLISHED);
    let store = master_store();
    for (sample, number) in samples.iter().zip([3, 2, 1]) {
        let snapshot = format!("master-{number:032}");
        let served = published::manifest(store.path(), Some(&snapshot), contract_scope()).unwrap();
        assert_eq!(std::str::from_utf8(&served.bytes).unwrap(), sample);
    }
    let mut provenance = Vec::new();
    for sample in &samples {
        let manifest: PublishedManifest = round_trip(sample);
        manifest.validate(&contract_scope()).unwrap();
        provenance.push((
            manifest.resource_version.is_some(),
            manifest.source_manifest.release_version.is_some(),
        ));
        rejects_unknown_fields::<PublishedManifest>(sample, None);
    }
    assert_eq!(
        provenance,
        [
            (true, true),
            (false, false),
            (false, false),
            (false, true),
            (true, false)
        ]
    );
}

#[test]
fn installed_snapshot_files_keep_their_bytes() {
    let snapshot = |number: u32| format!("master-{number:032}");
    let read = |number, file: &str| {
        let path = directory().join("master-store").join(snapshot(number));
        std::fs::read_to_string(path.join(file)).unwrap()
    };
    for number in [1, 2, 3] {
        round_trip::<Manifest>(&read(number, "MasterManifest.json"));
    }
    for number in [2, 3] {
        round_trip::<Inventory>(&read(number, "tables.json"));
        rejects_unknown_fields::<Inventory>(&read(number, "tables.json"), None);
        round_trip::<Publication>(&read(number, "publication.json"));
        rejects_unknown_fields::<Publication>(&read(number, "publication.json"), None);
    }
    let receipt = |number, version: &str, tables, json_bytes, source, resource: Option<&str>| {
        serde_json::to_string(&ImportReceipt {
            version: version.into(),
            snapshot: snapshot(number),
            tables,
            json_bytes,
            source,
            region: Region::Jp,
            resource_version: resource.map(str::to_owned),
        })
        .unwrap()
    };
    assert_eq!(
        receipt(2, "1.1.0.20", 1, 29, "remote", None),
        read(2, "receipt.json")
    );
    let version = "1.3.0/0123456789abcdef0123456789abcdef";
    assert_eq!(
        receipt(3, version, 2, 72, "registry", Some("1.3.1")),
        read(3, "receipt.json")
    );
}

/// The store has snapshots without an index, without an asset version and with
/// `releaseVersion`; none of these may change how tables are identified.
#[test]
fn master_content_hashes_match_the_independent_vectors() {
    let vector = vector("content_hash");
    let scope: Scope = serde_json::from_value(vector["scope"].clone()).unwrap();
    let store = directory().join("master-store");
    let snapshots = vector["snapshots"].as_object().unwrap();
    assert_eq!(snapshots.len(), 3);
    for (snapshot, expected) in snapshots {
        let document = published::manifest(&store, Some(snapshot), scope.clone()).unwrap();
        let manifest: PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
        assert_eq!(manifest.content_sha256, expected.as_str().unwrap());
        manifest.validate(&scope).unwrap();
    }
}
