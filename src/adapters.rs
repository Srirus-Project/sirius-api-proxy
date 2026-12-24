//! Joins the ports of the workers to the game client. Neither side knows the other, so this package
//! needs types of its own for it.
use crate::client::GameClient;
use sirius_core::{error::AppError, future::BoxFuture};
use sirius_dispatch::source::SnapshotSource;
use sirius_internal::snapshot::ResourceSnapshot;
use sirius_master_pipeline::target::{MasterTarget, MasterTargetSource, TargetError};
use std::sync::Arc;

/// The Master data that the game of this client announces.
pub(crate) struct GameMasterTargets(pub(crate) Arc<GameClient>);
impl MasterTargetSource for GameMasterTargets {
    fn current(&self) -> BoxFuture<'_, Result<MasterTarget, TargetError>> {
        Box::pin(async {
            match self.0.announced_master().await {
                Ok(announced) => Ok(MasterTarget {
                    version: announced.version,
                    resource_version: announced.resource_version,
                    root: announced.cdn_root,
                    password: announced.cdn_password,
                }),
                Err(AppError::Maintenance(_)) => Err(TargetError::Maintenance),
                Err(_) => Err(TargetError::Unavailable),
            }
        })
    }
}

/// The resources that the game of this client has.
pub(crate) struct GameSnapshots(pub(crate) Arc<GameClient>);
impl SnapshotSource for GameSnapshots {
    fn refresh(&self) -> BoxFuture<'_, Result<ResourceSnapshot, AppError>> {
        Box::pin(self.0.refresh_resource_snapshot())
    }
}
