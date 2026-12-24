//! Identities and a source for tests.
use crate::{
    jobs::{Operation, Request},
    outbox::Identity,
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
