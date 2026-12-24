//! Identities, a source and the steps of the worker for tests.
use crate::{
    outbox::{Error, Identity, Outbox},
    source::SnapshotSource,
};
use sirius_core::{error::AppError, future::BoxFuture, region::Region};
use sirius_internal::snapshot::ResourceSnapshot;

/// A delivery of all resources of this version of the JP release for iOS.
pub fn identity(version: &str) -> Identity {
    Identity {
        destination_sha256: "a".repeat(64),
        request: Request {
            region: Region::Jp,
            profile: "full".into(),
            operation: Operation::Update,
        },
        profile_revision: "1".into(),
        environment: "release".into(),
        platform: "iOS".into(),
        resource_version: version.into(),
        platform_hash: "hash".into(),
        require_full_catalog: true,
        require_full_export: true,
        require_publication: false,
    }
}

/// A game that never answers.
pub struct NoSnapshots;
impl SnapshotSource for NoSnapshots {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        Box::pin(async { Err(AppError::SnapshotUnavailable) })
    }
}

/// The client of the updater and the codes, which only the worker uses.
pub use crate::{
    failure::FailureCode,
    jobs::{Client, Operation, Request},
};
/// What only the worker does with its ledger, for a test that owns one without a worker.
pub trait Steps {
    fn observe(&mut self, identity: Identity) -> Result<String, Error>;
    fn begin_send(&mut self, key: &str) -> Result<(), Error>;
    fn acknowledge(&mut self, key: &str, id: &str) -> Result<(), Error>;
    /// Without a publication.
    fn complete(&mut self, key: &str, id: &str, catalog_sha256: &str) -> Result<(), Error>;
    fn fail(&mut self, key: &str, code: FailureCode) -> Result<(), Error>;
}
impl Steps for Outbox {
    fn observe(&mut self, identity: Identity) -> Result<String, Error> {
        Outbox::observe(self, identity)
    }
    fn begin_send(&mut self, key: &str) -> Result<(), Error> {
        Outbox::begin_send(self, key)
    }
    fn acknowledge(&mut self, key: &str, id: &str) -> Result<(), Error> {
        Outbox::acknowledge(self, key, id)
    }
    fn complete(&mut self, key: &str, id: &str, catalog_sha256: &str) -> Result<(), Error> {
        Outbox::complete(self, key, id, catalog_sha256, None)
    }
    fn fail(&mut self, key: &str, code: FailureCode) -> Result<(), Error> {
        Outbox::fail(self, key, code)
    }
}
