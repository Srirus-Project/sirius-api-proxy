//! One region: its game, what its routes work with, the routes and the workers.
use super::WorkerSet;
use crate::config::{
    credentials::{self, Inbound},
    Config, Process, Profile,
};
use axum::Router;
use sirius_api::{dispatch, peer, router, RegionState};
use sirius_core::{
    error::{with_causes, AppError},
    problems::ConfigProblem,
    region::Region as Name,
};
use sirius_game::{GameClient, GameSettings};
use sirius_global_sdk::SdkSessions;
use sirius_http::{health::regions::Probe, request_id};
use sirius_internal::paths;
use sirius_master::admission::Gate;
use sirius_master_pipeline::hub::PublicationHub;
use std::{error::Error, fmt, sync::Arc};

pub(super) struct Region {
    pub router: Router,
    pub workers: WorkerSet,
    /// The part that the metrics and the health have to look at.
    pub state: Arc<RegionState>,
}
impl Region {
    /// Asks the region how it is. To be called before its workers are started.
    pub fn probe(&self) -> Probe {
        let dispatcher = self.workers.asset_dispatchers.first();
        let dispatcher = dispatcher.map(|(_, worker)| worker.control());
        let state = self.state.clone();
        Arc::new(move || {
            let (state, dispatcher) = (state.clone(), dispatcher.clone());
            Box::pin(async move { state.health(dispatcher.as_ref()).await })
        })
    }
}

/// `tokens` are those that the callers of this region present.
pub(super) fn build(
    profile: &Profile<'_>,
    tokens: Inbound,
    sdk_sessions: &Arc<SdkSessions>,
    process: &Process<'_>,
) -> Result<Region, Box<dyn Error>> {
    parts(profile, tokens, sdk_sessions, process).map_err(|error| located(profile, error))
}
fn parts(
    profile: &Profile<'_>,
    tokens: Inbound,
    sdk_sessions: &Arc<SdkSessions>,
    process: &Process<'_>,
) -> Result<Region, Box<dyn Error>> {
    let config = profile.config;
    let client = GameClient::with_sdk_sessions(game(profile), sdk_sessions.clone())?;
    let (state, hub) = around(config, &client)?;
    let workers = WorkerSet::for_region(config, &client, &hub)?;
    let api_prefix = paths::public(config.region, process.regional_paths);
    let internal_prefix = paths::internal(config.region, process.regional_paths);
    for capability in tokens.internal.narrowed() {
        tracing::info!(
            event = "internal_token_narrow",
            region = config.region.name(),
            setting = profile.setting(&credentials::narrow(capability)),
            "Internal route has a token of its own"
        );
    }
    let mut routes = Router::new();
    for (_, worker) in &workers.asset_dispatchers {
        routes = routes.merge(dispatch::router(
            worker.control(),
            &format!("{internal_prefix}/asset-dispatch"),
            tokens.internal.full().to_owned(),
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
        .merge(router::internal(&state, &internal_prefix, &tokens.internal));
    let router = request_id::in_region(router, config.region.name());
    Ok(Region {
        router,
        workers,
        state: Arc::new(state),
    })
}

/// The game of a region and the hub of its workers for a command that does one thing. Refuses what
/// the service refuses, also in the parts that the command does not use.
pub(crate) fn for_command(
    profile: &Profile<'_>,
) -> Result<(Arc<GameClient>, Arc<PublicationHub>), Box<dyn Error>> {
    credentials::readable(profile).map_err(AppError::Settings)?;
    let client = || {
        let client = GameClient::new(game(profile))?;
        let (_, hub) = around(profile.config, &client)?;
        Ok((client, hub))
    };
    client().map_err(|error: Box<dyn Error>| located(profile, error))
}

/// What the client of the game is built from. Somebody who names the bundle of JP for another region
/// learns that it is not used.
fn game(profile: &Profile<'_>) -> GameSettings {
    let config = profile.config;
    let settings = config.game_settings();
    if config.protocol_is_replaced() {
        tracing::warn!(
            error_code = "protocol_directory_replaced",
            region = config.region.name(),
            setting = profile.setting("protocol_directory"),
            "the default bundle of JP is of no use to this region, which uses {} instead",
            settings.protocol_directory.display()
        );
    }
    settings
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

/// What kept a region from being built, unless it is a setting.
#[derive(Debug)]
struct RegionError {
    region: Name,
    cause: Box<dyn Error>,
}
impl fmt::Display for RegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "region {}: {}", self.region.name(), self.cause)
    }
}
impl Error for RegionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.cause)
    }
}
/// Adds to `error` which region it is about, and for a setting its path in the document.
fn located(profile: &Profile<'_>, error: Box<dyn Error>) -> Box<dyn Error> {
    let cause = match error.downcast::<AppError>().map(|error| *error) {
        Ok(AppError::Settings(problems)) => {
            return AppError::Settings(problems.under(&profile.path)).into();
        }
        Ok(AppError::ProtocolDefinition) => {
            return AppError::from(protocol_problem(profile)).into();
        }
        Ok(error) => error.into(),
        Err(error) => error,
    };
    let region = profile.config.region;
    RegionError { region, cause }.into()
}
/// Which file of the bundle is wrong, and how.
fn protocol_problem(profile: &Profile<'_>) -> ConfigProblem {
    let config = profile.config;
    let settings = config.game_settings();
    let reason = match settings.protocol_fault() {
        Some(fault) => with_causes(&fault),
        None => "the bundle could not be used".into(),
    };
    let directory = settings.protocol_directory.display();
    let message = match config.protocol_directory {
        Some(_) if !config.protocol_is_replaced() => reason,
        _ => format!("in the default bundle {directory}: {reason}"),
    };
    ConfigProblem::new(profile.setting("protocol_directory"), message)
}
