//! What a service does beside answering requests.
use crate::{
    adapters::{GameMasterTargets, GameSnapshots},
    config::Config,
};
use sirius_core::region::Region;
use sirius_dispatch::worker as dispatch;
use sirius_game::{keepalive, GameClient};
use sirius_master_pipeline::{
    database_stage, git_stage,
    hub::PublicationHub,
    notify,
    sync::Syncer,
    update::{MasterUpdater, UpdateError},
};
use sirius_registry::{Notifier, Owner};
use std::{error::Error, future::Future, sync::Arc};
use tokio::{sync::watch, task::JoinHandle};
use tracing::Instrument;

/// Workers of one kind, each with the region that it works for.
type Regional<W> = Vec<(Region, W)>;

/// The workers of all regions by their kind. None of them runs before [`WorkerSet::spawn`].
#[derive(Default)]
pub(crate) struct WorkerSet {
    pub updaters: Regional<Arc<MasterUpdater>>,
    pub syncers: Regional<Arc<Syncer>>,
    pub asset_dispatchers: Regional<dispatch::Worker>,
    pub notifiers: Regional<notify::Worker>,
    pub git_publishers: Regional<git_stage::Worker>,
    pub sdk_keepalives: Regional<keepalive::Worker>,
    pub database_publishers: Regional<database_stage::Worker>,
}
impl WorkerSet {
    /// Those that the configuration of one region asks for. `client` is the one of its game, and
    /// `hub` the one that its routes report from.
    pub(super) fn for_region(
        config: &Config,
        client: &Arc<GameClient>,
        hub: &Arc<PublicationHub>,
    ) -> Result<Self, Box<dyn Error>> {
        // The order decides which of several faults an operator sees.
        let region = config.region;
        let mut workers = Self::default();
        let keepalive = keepalive::Worker::for_client(client.clone());
        workers
            .sdk_keepalives
            .extend(keepalive.map(|worker| (region, worker)));
        if config.asset_dispatch.is_some() {
            let snapshots = Box::new(GameSnapshots(client.clone()));
            let worker = dispatch::Worker::new(config.dispatch_settings()?, snapshots)?;
            workers.asset_dispatchers.push((region, worker));
        }
        if config.master_database.is_some() {
            let worker = database_stage::Worker::new(config.database_settings()?, hub.clone())?;
            workers.database_publishers.push((region, worker));
        }
        if config.master_git.is_some() {
            let worker = git_stage::Worker::new(config.git_settings()?, hub.clone())?;
            workers.git_publishers.push((region, worker));
        }
        if config.master_notify.is_some() {
            let worker = notify::Worker::new(config.notify_settings()?, hub.clone())?;
            workers.notifiers.push((region, worker));
        }
        if config.master_sync.is_some() {
            let worker = Syncer::new(config.sync_settings()?, Some(hub.clone()))?;
            workers.syncers.push((region, worker));
        }
        if config.master_update.is_some() {
            let worker = master_updater(config, client.clone(), hub.clone())?;
            workers.updaters.push((region, worker));
        }
        Ok(workers)
    }

    /// Adds the workers of another region.
    pub(super) fn append(&mut self, other: Self) {
        let Self {
            updaters,
            syncers,
            asset_dispatchers,
            notifiers,
            git_publishers,
            sdk_keepalives,
            database_publishers,
        } = other;
        self.updaters.extend(updaters);
        self.syncers.extend(syncers);
        self.asset_dispatchers.extend(asset_dispatchers);
        self.notifiers.extend(notifiers);
        self.git_publishers.extend(git_publishers);
        self.sdk_keepalives.extend(sdk_keepalives);
        self.database_publishers.extend(database_publishers);
    }

    /// Starts every worker. Each ends when `stopping` becomes true. The service waits for them in the
    /// order of the answer.
    pub(crate) fn spawn(self, stopping: &watch::Receiver<bool>) -> Vec<JoinHandle<()>> {
        let Self {
            updaters,
            syncers,
            asset_dispatchers,
            notifiers,
            git_publishers,
            sdk_keepalives,
            database_publishers,
        } = self;
        let mut tasks = Vec::new();
        tasks.extend(spawn_all("master_update", updaters, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("master_sync", syncers, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("asset_dispatch", asset_dispatchers, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("master_notify", notifiers, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("master_git", git_publishers, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("sdk_keepalive", sdk_keepalives, |w| {
            w.run(stopping.clone())
        }));
        tasks.extend(spawn_all("master_database", database_publishers, |w| {
            w.run(stopping.clone())
        }));
        tasks
    }
}
fn spawn_all<W, F>(
    name: &'static str,
    workers: Regional<W>,
    run: impl Fn(W) -> F,
) -> impl Iterator<Item = JoinHandle<()>>
where
    F: Future<Output = ()> + Send + 'static,
{
    let workers = workers.into_iter();
    workers.map(move |(region, worker)| spawn(name, region, run(worker)))
}
/// Starts a worker in a span, so that all it writes to the log names it and its region. The workers of
/// a region have the names of their sections in the configuration.
fn spawn(
    name: &'static str,
    region: Region,
    work: impl Future<Output = ()> + Send + 'static,
) -> JoinHandle<()> {
    let span = tracing::info_span!("worker", worker = name, region = region.name());
    tokio::spawn(work.instrument(span))
}

/// The same as [`WorkerSet::spawn`] for the workers of a standalone registry, which serves `region`.
pub(crate) fn spawn_registry(
    region: Region,
    owner: Option<Arc<Owner>>,
    notifier: Option<Notifier>,
    stopping: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let owner = owner.map(|w| spawn("registry_owner", region, w.run(stopping.clone())));
    let notifier = notifier.map(|w| spawn("registry_notify", region, w.run(stopping.clone())));
    owner.into_iter().chain(notifier).collect()
}

/// The updater of the Master data that the game of `client` announces.
pub(crate) fn master_updater(
    config: &Config,
    client: Arc<GameClient>,
    hub: Arc<PublicationHub>,
) -> Result<Arc<MasterUpdater>, UpdateError> {
    let targets = Box::new(GameMasterTargets(client));
    MasterUpdater::new(config.update_settings()?, targets, hub)
}
