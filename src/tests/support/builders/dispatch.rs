//! The dispatch worker of a region.

use crate::{adapters::GameSnapshots, asset_dispatch::Worker, client::GameClient, config::Config};
pub(crate) use sirius_dispatch::fixtures::{identity as archive_dispatch_identity, NoSnapshots};
use std::{error::Error, sync::Arc};

/// The worker of a region with this client.
pub(crate) fn dispatch_worker(cfg: &Config, c: &Arc<GameClient>) -> Result<Worker, Box<dyn Error>> {
    let snapshots = Box::new(GameSnapshots(c.clone()));
    Ok(Worker::new(cfg.dispatch_settings()?, snapshots)?)
}
