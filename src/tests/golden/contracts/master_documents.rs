//! Published manifests and the files of an installed snapshot, byte for byte.

use super::{contract_scope, fixtures, master_store, rejects_unknown_fields, round_trip, samples};
use crate::{
    master_registry::{self as registry, Inventory, Publication, PublishedManifest},
    region::Region,
};
use sirius_master::{manifest::Manifest, snapshot::ImportReceipt};

const PUBLISHED: &str = "published-manifests.jsonl";

/// Newest first: with an asset version and `releaseVersion`, without both, and a snapshot from
/// before the index. The last two samples are the newest with one of the two fields each.
#[test]
fn published_manifests_keep_their_bytes_with_and_without_provenance() {
    let samples = samples(PUBLISHED);
    let store = master_store();
    for (sample, number) in samples.iter().zip([3, 2, 1]) {
        let snapshot = format!("master-{number:032}");
        let served = registry::manifest(store.path(), Some(&snapshot), contract_scope()).unwrap();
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
        let path = fixtures().join("master-store").join(snapshot(number));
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
