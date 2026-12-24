//! Delivery identities and the worker without its game.

use crate::{adapters::GameSnapshots, asset_dispatch::Worker, client::GameClient, config::Config};
use sirius_core::{error::AppError, future::BoxFuture};
use sirius_dispatch::source::SnapshotSource;
use sirius_internal::snapshot::ResourceSnapshot;
use std::{error::Error, sync::Arc};

/// The worker of a region with this client.
pub(crate) fn dispatch_worker(cfg: &Config, c: &Arc<GameClient>) -> Result<Worker, Box<dyn Error>> {
    Worker::new(cfg.dispatch_settings()?, Box::new(GameSnapshots(c.clone())))
}

/// A game that never answers.
pub(crate) struct NoSnapshots;
impl SnapshotSource for NoSnapshots {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        Box::pin(async { Err(AppError::SnapshotUnavailable) })
    }
}

pub(crate) fn archive_dispatch_identity(version: &str) -> crate::asset_outbox::Identity {
    crate::asset_outbox::Identity {
        destination_sha256: "a".repeat(64),
        request: crate::asset_jobs::Request {
            region: crate::region::Region::Jp,
            profile: "full".into(),
            operation: crate::asset_jobs::Operation::Update,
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
