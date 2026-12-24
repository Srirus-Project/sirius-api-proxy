//! The delivery ledger and its archive.

use crate::{failure::FailureCode, fixtures};

#[test]
fn asset_outbox_preserves_ambiguous_delivery_and_terminal_identity_across_restart() {
    use crate::{
        jobs::{Operation, Request},
        outbox::{Error, Identity, Outbox, State},
    };
    use sirius_core::region::Region;
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: true,
    };
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert!(matches!(
        Outbox::open(directory.path(), 2),
        Err(Error::Locked)
    ));
    let key = store.observe(identity.clone()).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    let id = uuid::Uuid::new_v4().to_string();
    assert!(store.acknowledge(&key, &id).is_err());
    store.begin_send(&key).unwrap();
    let sending = store.entries()[&key].state.clone();
    drop(store);
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert_eq!(store.entries()[&key].state, sending);
    store.begin_send(&key).unwrap();
    assert_eq!(store.entries()[&key].state, sending);
    store.acknowledge(&key, &id).unwrap();
    assert!(store
        .acknowledge(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    assert!(store
        .complete(
            &key,
            &uuid::Uuid::new_v4().to_string(),
            &"b".repeat(64),
            None
        )
        .is_err());
    store.complete(&key, &id, &"b".repeat(64), None).unwrap();
    assert!(store.begin_send(&key).is_err());
    drop(store);
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert!(matches!(
        store.entries()[&key].state,
        State::Completed { .. }
    ));
    let mut revised = identity.clone();
    revised.profile_revision = "2".into();
    let second = store.observe(revised).unwrap();
    assert_ne!(second, key);
    store.fail(&second, FailureCode::JobPruned).unwrap();
    assert!(store.begin_send(&second).is_err());
    let mut next = identity.clone();
    next.resource_version = "version-2".into();
    assert!(matches!(store.observe(next), Err(Error::Full)));
    for variant in 0..6 {
        let mut other = identity.clone();
        match variant {
            0 => other.request.region = Region::En,
            1 => other.destination_sha256 = "c".repeat(64),
            2 => other.request.profile = "subset".into(),
            3 => other.environment = "review".into(),
            4 => other.platform = "Android".into(),
            _ => other.require_full_export = false,
        }
        assert_ne!(identity.key().unwrap(), other.key().unwrap());
    }
}

#[test]
fn asset_outbox_failed_writes_and_corrupt_state_never_acknowledge_dispatch() {
    use crate::{
        jobs::{Operation, Request},
        outbox::{Error, Identity, Outbox, State},
    };
    use sirius_core::region::Region;
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 2).unwrap();
    let key = store.observe(identity.clone()).unwrap();
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(store.begin_send(&key), Err(Error::Storage)));
    assert_eq!(store.entries()[&key].state, State::Pending);
    std::fs::remove_dir(&path).unwrap();
    store.begin_send(&key).unwrap();
    drop(store);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["entries"][&key]["identity"]["resource_version"] = "tampered".into();
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(matches!(
        Outbox::open(directory.path(), 2),
        Err(Error::Storage)
    ));
    let mut invalid = identity;
    invalid.request.region = Region::Cn;
    assert!(matches!(invalid.key(), Err(Error::Invalid)));
}

#[test]
fn outbox_refusal_returns_only_sending_entries_to_pending() {
    use crate::outbox::{Outbox, State};
    let directory = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(directory.path(), 4).unwrap();
    let identity = crate::outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::jobs::Request {
            region: sirius_core::region::Region::Jp,
            profile: "full".into(),
            operation: crate::jobs::Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "production".into(),
        platform: "iOS".into(),
        resource_version: "version-1".into(),
        platform_hash: "hash-1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let key = store.observe(identity).unwrap();
    assert!(store.refused(&key).is_err());
    store.begin_send(&key).unwrap();
    store.refused(&key).unwrap();
    assert_eq!(store.entries()[&key].state, State::Pending);
    store.fail(&key, FailureCode::SubmissionRefused).unwrap();
    assert!(store.refused(&key).is_err());
}

#[test]
fn asset_outbox_adoption_recovers_existing_work_without_resetting_history() {
    use crate::{
        jobs::{Operation, Request},
        outbox::{Identity, Outbox, State},
    };
    use sirius_core::region::Region;
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "r1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    let key = store.observe(identity.clone()).unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    assert!(store.adopt(&key, &id).is_err());
    store.begin_send(&key).unwrap();
    store.fail(&key, FailureCode::SubmissionAmbiguous).unwrap();
    assert!(store.adopt(&key, "../not-a-job").is_err());
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(store.adopt(&key, &id).is_err());
    assert!(matches!(store.entries()[&key].state, State::Failed { .. }));
    std::fs::remove_dir(&path).unwrap();
    store.adopt(&key, &id).unwrap();
    store.adopt(&key, &id).unwrap();
    assert!(store
        .adopt(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    drop(store);
    let mut store = Outbox::open(directory.path(), 10).unwrap();
    assert_eq!(
        store.entries()[&key].state,
        State::Submitted { job_id: id.clone() }
    );
    store.complete(&key, &id, &"b".repeat(64), None).unwrap();
    assert!(store.adopt(&key, &id).is_err());
    let mut other = identity;
    other.resource_version = "r2".into();
    let other = store.observe(other).unwrap();
    store.begin_send(&other).unwrap();
    store
        .acknowledge(&other, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    store.fail(&other, FailureCode::JobFailed).unwrap();
    assert!(store.adopt(&other, &id).is_err());
    assert_eq!(store.entries().len(), 2);
}

#[test]
fn asset_outbox_rotates_blocked_jobs_across_batches_and_restarts() {
    use crate::{
        jobs::{Operation, Request},
        outbox::{Error, Identity, Outbox},
    };
    use sirius_core::region::Region;
    let directory = tempfile::tempdir().unwrap();
    let identity = Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: "r1".into(),
        platform_hash: "h1".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    };
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    assert!(store.next_batch(16).unwrap().is_empty());
    assert!(matches!(store.next_batch(0), Err(Error::Invalid)));
    assert!(matches!(store.next_batch(257), Err(Error::Invalid)));
    for i in 0..35 {
        let mut identity = identity.clone();
        identity.resource_version = format!("r{i}");
        let key = store.observe(identity).unwrap();
        store.begin_send(&key).unwrap();
        store
            .acknowledge(&key, &uuid::Uuid::new_v4().to_string())
            .unwrap();
    }
    let first = store.next_batch(16).unwrap();
    assert_eq!(first.len(), 16);
    let expected: Vec<_> = store.entries().keys().cloned().collect();
    assert_eq!(
        first.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        expected[..16]
    );
    drop(store);
    let mut store = Outbox::open(directory.path(), 100).unwrap();
    let second = store.next_batch(16).unwrap();
    assert_eq!(
        second.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
        expected[16..32]
    );
    let third = store.next_batch(16).unwrap();
    assert_eq!(third[0].0, expected[32]);
    assert_eq!(third[3].0, expected[0]);
    let visited: std::collections::HashSet<_> = first
        .iter()
        .chain(second.iter())
        .chain(third.iter())
        .map(|(key, _)| key.clone())
        .collect();
    assert_eq!(visited.len(), 35); // None of the jobs had to complete for later work to advance.
    for key in &expected {
        store.fail(key, FailureCode::JobFailed).unwrap();
    }
    assert!(store.next_batch(16).unwrap().is_empty());
    let mut added = identity;
    added.resource_version = "new".into();
    let key = store.observe(added).unwrap();
    assert_eq!(store.next_batch(16).unwrap()[0].0, key);
    let before = std::fs::read(directory.path().join("outbox.json")).unwrap();
    let path = directory.path().join("outbox.json");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(store.next_batch(16), Err(Error::Storage)));
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, before).unwrap();
    assert_eq!(store.next_batch(16).unwrap().len(), 1);
}

#[test]
fn dispatch_archive_preserves_deduplication_capacity_and_recovers_interrupted_commit() {
    use crate::outbox::{Error, Outbox};
    let root = tempfile::tempdir().unwrap();
    let mut store = Outbox::open(root.path(), 1).unwrap();
    let identity = fixtures::identity("v1");
    let key = store.observe(identity.clone()).unwrap();
    let job = uuid::Uuid::new_v4().to_string();
    assert!(matches!(
        store.archive_completed(&key, &job),
        Err(Error::Invalid)
    ));
    store.begin_send(&key).unwrap();
    assert!(store.archive_completed(&key, &job).is_err());
    store.acknowledge(&key, &job).unwrap();
    assert!(store.archive_completed(&key, &job).is_err());
    store.next_batch(1).unwrap(); // Cursor points at the soon-to-be-archived entry.
    store.complete(&key, &job, &"b".repeat(64), None).unwrap();
    assert!(store
        .archive_completed(&key, &uuid::Uuid::new_v4().to_string())
        .is_err());
    assert!(matches!(
        store.observe(fixtures::identity("v2")),
        Err(Error::Full)
    ));
    let path = root.path().join("outbox.json");
    let before = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        store.archive_completed(&key, &job),
        Err(Error::Storage)
    ));
    assert!(store.entries().contains_key(&key));
    assert!(store.archived(&key).unwrap().is_some());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, before).unwrap();
    drop(store);
    let mut store = Outbox::open(root.path(), 1).unwrap();
    let entry = store.archive_completed(&key, &job).unwrap();
    assert!(store.entries().is_empty());
    assert_eq!(store.archive_completed(&key, &job).unwrap(), entry);
    // Another delivery, which the return of the first one leaves alone.
    let mut elsewhere = fixtures::identity("v2");
    elsewhere.request.profile = "subset".into();
    let second = store.observe(elsewhere).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert_eq!(store.entries().len(), 1);
    assert_eq!(store.next_batch(1).unwrap()[0].0, second);
    drop(store);
    let mut store = Outbox::open(root.path(), 1).unwrap();
    assert_eq!(store.observe(identity.clone()).unwrap(), key);
    assert!(!store.entries().contains_key(&key));
    let archive = root.path().join("completed").join(format!("{key}.json"));
    std::fs::write(&archive, b"corrupt").unwrap();
    assert!(matches!(store.observe(identity), Err(Error::Storage)));
    assert!(store.archived("../../escape").is_err());
    assert!(store.archive_completed(&second, &job).is_err());
    store
        .fail(&second, FailureCode::SubmissionAmbiguous)
        .unwrap();
    assert!(store.archive_completed(&second, &job).is_err());
}
