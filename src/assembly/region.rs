//! One region: its game, what its routes work with, the routes and the workers.
use super::WorkerSet;
use crate::config::{credentials::Inbound, Config, Process};
use axum::Router;
use sirius_api::{dispatch, peer, router, RegionState};
use sirius_core::error::AppError;
use sirius_game::GameClient;
use sirius_global_sdk::SdkSessions;
use sirius_http::request_id;
use sirius_internal::paths;
use sirius_master::admission::Gate;
use sirius_master_pipeline::hub::PublicationHub;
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
    let client = GameClient::with_sdk_sessions(config.game_settings(), sdk_sessions.clone())?;
    let (state, hub) = around(config, &client)?;
    let workers = WorkerSet::for_region(config, &client, &hub)?;
    let api_prefix = paths::public(config.region, process.regional_paths);
    let internal_prefix = paths::internal(config.region, process.regional_paths);
    let mut routes = Router::new();
    for (_, worker) in &workers.asset_dispatchers {
        routes = routes.merge(dispatch::router(
            worker.control(),
            &format!("{internal_prefix}/asset-dispatch"),
            tokens.internal.clone(),
        ));
    }
    // Whatever wraps the routes of a region later must keep to the rule of `peer::router`.
    if let Some(token) = tokens.peer {
        let prefix = format!("{internal_prefix}/peer");
        routes = routes.merge(peer::router(client, &prefix, token));
    }
    let router = routes
        .merge(router::public(
            &state,
            &api_prefix,
            tokens.public,
            process.http_compression,
        ))
        .merge(router::internal(&state, &internal_prefix, tokens.internal));
    let router = request_id::in_region(router, config.region.name());
    Ok(Region { router, workers })
}

/// The game of a region and the hub of its workers for a command that does one thing. Refuses what
/// the service refuses, also in the parts that the command does not use.
pub(crate) fn for_command(
    config: &Config,
) -> Result<(Arc<GameClient>, Arc<PublicationHub>), AppError> {
    let client = GameClient::new(config.game_settings())?;
    let (_, hub) = around(config, &client)?;
    Ok((client, hub))
}

/// What the routes work with around the client of the game, and the hub that they share with the
/// workers.
fn around(
    config: &Config,
    client: &Arc<GameClient>,
) -> Result<(RegionState, Arc<PublicationHub>), AppError> {
    let settings = config.api_settings()?;
    let hub = Arc::new(PublicationHub::new(config.scope(), config.workers()));
    let state = RegionState::new(settings, client.clone(), hub.clone(), Gate::tables())?;
    Ok((state, hub))
}
