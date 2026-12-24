//! Regions and workers for tests, put together as in the service.

pub(crate) mod global;

use super::prepare_registry_behind;
use crate::{
    adapters::GameSnapshots,
    config::{
        credentials::{self, Accepted},
        fixtures::access_log_config,
        Config, Profile, VERSION,
    },
};
use axum::Router;
use serde_json::{json, Value};
use sirius_api::fixtures::ServedRegion;
use sirius_core::{error::AppError, problems::ConfigProblems, rpc::PROFILE, scope::Scope};
use sirius_dispatch::worker::Worker;
use sirius_game::GameClient;
use sirius_http::{access_log::AccessLog, error::json_client_errors, health};
use sirius_master::{admission::Gate, fixtures::registry_scope, published, retention::Retention};
#[cfg(unix)]
use sirius_master_pipeline::git_stage;
use sirius_master_pipeline::{
    database_stage,
    hub::PublicationHub,
    notify,
    sync::{self, Syncer},
    update::MasterUpdater,
};
use sirius_registry::{Config as RegistryConfig, Prepared};
use sirius_telemetry::sink;
use sirius_testkit::game_server::Fixture;
use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::Arc,
};

/// Applies the rules about credentials to these regions.
pub(crate) fn separate(configs: &[&Config]) -> Result<Accepted, ConfigProblems> {
    let profiles: Vec<_> = configs.iter().map(|c| Profile::alone(c)).collect();
    credentials::separate(&profiles, None)
}

/// A client with the game of the test.
pub(crate) fn client(f: &Fixture, mut cfg: Config) -> Arc<GameClient> {
    cfg.endpoint = f.url.clone();
    GameClient::for_test(cfg.game_settings())
}

pub(crate) async fn profile_call(c: &Arc<GameClient>) -> Result<Value, AppError> {
    c.call(PROFILE, json!({"playerProfileId":"1"})).await
}

/// What the API serves for a region with the client of [`client`].
pub(crate) fn api_region(f: &Fixture, cfg: Config) -> ServedRegion {
    region_around(&cfg, client(f, cfg.clone()))
}

/// The same for a region that contacts no game in the test.
pub(crate) fn idle_region(cfg: &Config) -> ServedRegion {
    region_around(cfg, GameClient::new(cfg.game_settings()).unwrap())
}

/// The same around a client that the test uses on its own, too.
pub(crate) fn region_around(cfg: &Config, client: Arc<GameClient>) -> ServedRegion {
    region_with_gate(cfg, client, Gate::tables())
}

/// The same with a gate for Master tables that the test holds.
pub(crate) fn region_with_gate(
    cfg: &Config,
    client: Arc<GameClient>,
    tables: Gate,
) -> ServedRegion {
    ServedRegion::new(cfg.api_settings().unwrap(), cfg.workers(), client, tables).unwrap()
}

/// The routes of a service that has only this region, with the tokens `api` and `internal`.
pub(crate) fn service_routes(region: &ServedRegion) -> Router {
    health::router("sirius-api-proxy", VERSION).merge(region.router("api", "internal"))
}

/// The updater of a region, connected to its client as in the service.
pub(crate) fn master_updater(
    cfg: &Config,
    region: &ServedRegion,
) -> Result<Arc<MasterUpdater>, Box<dyn Error>> {
    super::master_updater(cfg, region.client.clone(), region.hub.clone())
}

/// The other workers of a region around its hub, as in the service.
pub(crate) fn region_syncer(cfg: &Config, hub: Arc<PublicationHub>) -> Arc<Syncer> {
    Syncer::new(cfg.sync_settings().unwrap(), Some(hub)).unwrap()
}

/// Only the tests with a real Git repository need it, and those run on Unix.
#[cfg(unix)]
pub(crate) fn region_git_worker(cfg: &Config, hub: Arc<PublicationHub>) -> git_stage::Worker {
    git_stage::Worker::new(cfg.git_settings().unwrap(), hub).unwrap()
}

pub(crate) fn region_notifier(cfg: &Config, hub: Arc<PublicationHub>) -> notify::Worker {
    notify::Worker::new(cfg.notify_settings().unwrap(), hub).unwrap()
}

pub(crate) fn region_database_worker(
    cfg: &Config,
    hub: Arc<PublicationHub>,
) -> database_stage::Worker {
    database_stage::Worker::new(cfg.database_settings().unwrap(), hub).unwrap()
}

/// The syncer of a registry owner: it reports to no hub.
pub(crate) fn standalone_syncer(
    policy: sync::Config,
    scope: Scope,
    directory: PathBuf,
    retention: Option<Retention>,
) -> Result<Arc<Syncer>, AppError> {
    let settings = sync::Settings {
        token: policy.token()?,
        policy,
        scope,
        directory,
        retention,
    };
    Syncer::new(settings, None)
}

/// The worker of a region with this client.
pub(crate) fn dispatch_worker(cfg: &Config, c: &Arc<GameClient>) -> Result<Worker, Box<dyn Error>> {
    let snapshots = Box::new(GameSnapshots(c.clone()));
    Ok(Worker::new(cfg.dispatch_settings()?, snapshots)?)
}

/// The peer executor as `sirius_http::listener::serve` exposes it: access log inside,
/// `json_client_errors` outside.
pub(crate) fn peer_executor_app(c: Arc<GameClient>, directory: &Path) -> Router {
    let log = AccessLog::new(access_log_config(directory.join("access.log"))).unwrap();
    json_client_errors(log.wrap(sirius_api::peer::router(
        c,
        "/internal/v1/peer",
        "peer".into(),
    )))
}

/// The standalone registry with a gate that the test holds.
pub(crate) fn prepare_registry_with(cfg: &RegistryConfig, tables: Gate) -> Prepared {
    prepare_registry_behind(cfg, tables, |_| Ok(())).unwrap()
}

/// The content that the snapshots in `directory` have now, as a registry tells it.
pub(crate) fn try_served_hash(directory: &Path) -> Option<String> {
    let document = published::manifest(directory, None, registry_scope()).ok()?;
    let value: Value = serde_json::from_slice(&document.bytes).ok()?;
    value["content_sha256"].as_str().map(str::to_owned)
}

pub(crate) fn served_hash(directory: &Path) -> String {
    try_served_hash(directory).unwrap()
}

/// An application log file subscriber made the thread default for the returned guard.
pub(crate) fn capture_application_log(
    path: &Path,
) -> (
    tracing::subscriber::DefaultGuard,
    tracing_appender::non_blocking::WorkerGuard,
    tracing::Dispatch,
) {
    let config = sirius_telemetry::Config {
        level: sirius_telemetry::Level::Info,
        format: sink::Format::Json,
        output: sink::Output::File {
            path: path.to_path_buf(),
            rotation: sink::Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 128,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    // A second live dispatcher keeps callsite interest from being cached by parallel tests.
    let second = tracing::Dispatch::new(tracing_subscriber::registry());
    (tracing::subscriber::set_default(subscriber), guard, second)
}
