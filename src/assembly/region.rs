//! One region: its game, what its routes work with, the routes and the workers.
use super::WorkerSet;
use crate::{
    api, asset_dispatch_admin,
    client::GameClient,
    config::{credentials::Inbound, Config, Process},
    error::AppError,
    peer,
    region_runtime::RegionRuntime,
};
use axum::Router;
use sirius_global_sdk::SdkSessions;
use sirius_internal::paths;
use std::{error::Error, sync::Arc};

pub(super) struct Region {
    pub router: Router,
    pub workers: WorkerSet,
}

/// `tokens` are those that the callers of this region present.
pub(super) fn build(
    config: &Config,
    tokens: Inbound,
    sdk_sessions: &Arc<SdkSessions>,
    process: &Process<'_>,
) -> Result<Region, Box<dyn Error>> {
    let Inbound {
        public,
        internal,
        peer,
    } = tokens;
    let client = GameClient::with_sdk_sessions(config.game_settings(), sdk_sessions.clone())?;
    let runtime = RegionRuntime::new(config.runtime_settings()?, client.clone())?;
    let workers = WorkerSet::for_region(config, &client, runtime.hub())?;
    let api_prefix = paths::public(config.region, process.regional_paths);
    let internal_prefix = paths::internal(config.region, process.regional_paths);
    let mut router = Router::new();
    for worker in &workers.asset_dispatchers {
        router = router.merge(asset_dispatch_admin::router(
            worker.control(),
            &format!("{internal_prefix}/asset-dispatch"),
            internal.clone(),
        ));
    }
    if let Some(token) = peer {
        router = router.merge(peer::router(
            client,
            &format!("{internal_prefix}/peer"),
            token,
        ));
    }
    let router = router.merge(api::router_at(
        runtime,
        public,
        internal,
        &api_prefix,
        &internal_prefix,
        process.http_compression,
    ));
    Ok(Region { router, workers })
}

/// The game and the runtime of a region for a command that does one thing. Refuses what the service
/// refuses, also in the parts that the command does not use.
pub(crate) fn for_command(
    config: &Config,
) -> Result<(Arc<GameClient>, Arc<RegionRuntime>), AppError> {
    let client = GameClient::new(config.game_settings())?;
    let runtime = RegionRuntime::new(config.runtime_settings()?, client.clone())?;
    Ok((client, runtime))
}
