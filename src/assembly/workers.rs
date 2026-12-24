//! What a service does beside answering requests.
use crate::{
    adapters::{GameMasterTargets, GameSnapshots},
    config::Config,
};
use sirius_dispatch::worker as dispatch;
use sirius_game::{keepalive, GameClient};
use sirius_master_pipeline::{
    database_stage, git_stage,
    hub::PublicationHub,
    notify,
    sync::Syncer,
    update::{MasterUpdater, UpdateError},
};
use std::{error::Error, future::Future, sync::Arc};
use tokio::{sync::watch, task::JoinHandle};

/// The workers of all regions by their kind. None of them runs before [`WorkerSet::spawn`].
#[derive(Default)]
pub(crate) struct WorkerSet {
    pub updaters: Vec<Arc<MasterUpdater>>,
    pub syncers: Vec<Arc<Syncer>>,
    pub asset_dispatchers: Vec<dispatch::Worker>,
    pub notifiers: Vec<notify::Worker>,
    pub git_publishers: Vec<git_stage::Worker>,
    pub sdk_keepalives: Vec<keepalive::Worker>,
    pub database_publishers: Vec<database_stage::Worker>,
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
        let mut workers = Self::default();
        workers
            .sdk_keepalives
            .extend(keepalive::Worker::for_client(client.clone()));
        if config.asset_dispatch.is_some() {
            let snapshots = Box::new(GameSnapshots(client.clone()));
            workers.asset_dispatchers.push(dispatch::Worker::new(
                config.dispatch_settings()?,
                snapshots,
            )?);
        }
        if config.master_database.is_some() {
            workers
                .database_publishers
                .push(database_stage::Worker::new(
                    config.database_settings()?,
                    hub.clone(),
                )?);
        }
        if config.master_git.is_some() {
            workers
                .git_publishers
                .push(git_stage::Worker::new(config.git_settings()?, hub.clone())?);
        }
        if config.master_notify.is_some() {
            workers
                .notifiers
                .push(notify::Worker::new(config.notify_settings()?, hub.clone())?);
        }
        if config.master_sync.is_some() {
            workers
                .syncers
                .push(Syncer::new(config.sync_settings()?, Some(hub.clone()))?);
        }
        if config.master_update.is_some() {
            workers
                .updaters
                .push(master_updater(config, client.clone(), hub.clone())?);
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
        tasks.extend(spawn_all(updaters, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(syncers, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(asset_dispatchers, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(notifiers, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(git_publishers, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(sdk_keepalives, |w| w.run(stopping.clone())));
        tasks.extend(spawn_all(database_publishers, |w| w.run(stopping.clone())));
        tasks
    }
}
fn spawn_all<W, F>(workers: Vec<W>, run: impl Fn(W) -> F) -> impl Iterator<Item = JoinHandle<()>>
where
    F: Future<Output = ()> + Send + 'static,
{
    workers
        .into_iter()
        .map(move |worker| tokio::spawn(run(worker)))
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
