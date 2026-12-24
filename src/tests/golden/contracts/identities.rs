//! Identities that other processes, files and rows depend on, against `vectors.json`. An
//! independent script beside the fixtures computed the values.

use super::{fixtures, recorded_json};
use crate::{
    asset_outbox::Identity,
    global_sdk::SdkAccount,
    master_registry::{self as registry, History, PublishedManifest, Scope},
};
use serde_json::Value;
use std::path::Path;

fn vector(name: &str) -> Value {
    recorded_json("vectors.json")[name].take()
}
fn scope(vector: &Value) -> Scope {
    serde_json::from_value(vector["scope"].clone()).unwrap()
}

/// The asset updater deduplicates jobs by this key and the ledger is indexed by it.
#[test]
fn dispatch_identity_key_matches_the_independent_vector() {
    let vector = vector("dispatch_identity");
    let identity: Identity = serde_json::from_value(vector["identity"].clone()).unwrap();
    assert_eq!(identity.key().unwrap(), vector["key"]);
}

/// Peers compare this fingerprint before a call, and the native codecs are selected by it.
#[test]
fn default_bundle_fingerprints_match_the_independent_vectors() {
    let bundles = vector("protocol_bundles");
    let defaults = [
        crate::config::default_protocol_directory(),
        crate::config::default_global_protocol_directory(),
    ];
    assert_eq!(bundles.as_array().unwrap().len(), defaults.len());
    for (bundle, default) in bundles.as_array().unwrap().iter().zip(defaults) {
        assert_eq!(default, Path::new(bundle["directory"].as_str().unwrap()));
        let status = sirius_protocol::ProtocolBundle::load(&default)
            .unwrap()
            .status;
        assert_eq!(status.family.name(), bundle["family"].as_str().unwrap());
        assert_eq!(status.version, bundle["version"].as_str().unwrap());
        assert_eq!(status.sha256, bundle["sha256"].as_str().unwrap());
        assert_eq!(
            sirius_protocol::native_fingerprint(status.family),
            bundle["sha256"].as_str()
        );
    }
}

/// The store has snapshots without an index, without an asset version and with
/// `releaseVersion`; none of these may change how tables are identified.
#[test]
fn master_content_hashes_match_the_independent_vectors() {
    let vector = vector("content_hash");
    let store = fixtures().join("master-store");
    let snapshots = vector["snapshots"].as_object().unwrap();
    assert_eq!(snapshots.len(), 3);
    for (snapshot, expected) in snapshots {
        let document = registry::manifest(&store, Some(snapshot), scope(&vector)).unwrap();
        let manifest: PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
        assert_eq!(manifest.content_sha256, expected.as_str().unwrap());
        manifest.validate(&scope(&vector)).unwrap();
    }
}

/// Stored with a migrated scope; replaying `master-db-migrate` compares it.
#[test]
fn migration_plan_digest_matches_the_independent_vector() {
    let vector = vector("migration_plan");
    let store = fixtures().join("master-store");
    let mut history = registry::committed_history(&store, scope(&vector)).unwrap();
    assert_eq!(history.entries.len(), 3);
    let digest =
        |history: &History| crate::master_database::migration_plan_digest(history).unwrap();
    assert_eq!(digest(&history), vector["sha256"]);
    history.retention_boundary = true;
    assert_eq!(digest(&history), vector["sha256_with_retention_boundary"]);
}

/// Another name would forget the persisted SDK session of every identity.
#[test]
fn sdk_session_file_name_matches_the_independent_vector() {
    let vector = vector("sdk_session");
    let text = |name: &str| vector[name].as_str().unwrap().to_owned();
    let directory = tempfile::tempdir().unwrap();
    let sessions = crate::sdk_session::SdkSessions::open(Some(directory.path())).unwrap();
    let account = SdkAccount {
        uid: text("uid"),
        access_key: text("access_key"),
        id_token: "synthetic".into(),
        mid: None,
    };
    sessions.session(&account).validated(account);
    let file = directory.path().join(text("file"));
    let persisted: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(persisted["schema"], 1);
    assert_eq!(persisted["uid"], vector["uid"]);
    assert_eq!(
        persisted["access_key_fingerprint"],
        vector["access_key_fingerprint"]
    );
}
