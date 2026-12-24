//! Everything that the routes of one region work with, beside its workers.
use sirius_client_auth::Authenticator;
use sirius_core::{error::AppError, scope::Scope};
use sirius_game::GameClient;
use sirius_master::admission::Gate;
use sirius_master_db::Reader;
use sirius_master_pipeline::hub::PublicationHub;
use sirius_routing::QueryService;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// The configuration that a [`RegionState`] is built from.
pub struct Settings {
    pub scope: Scope,
    /// Absent when only this node answers.
    pub routing: Option<sirius_routing::Settings>,
    /// Absent when the region takes no tokens of single clients.
    pub client_auth: Option<ClientAuth>,
    pub master_directory: Option<PathBuf>,
    pub master_database: Option<sirius_master_db::Config>,
}
pub struct ClientAuth {
    pub policy: sirius_client_auth::Config,
    /// The other credentials of the region, from which those of `policy` must differ.
    pub protected: Vec<String>,
}

/// One part for each group of routes. No group sees the whole.
pub struct RegionState {
    pub(crate) scope: Scope,
    /// The game itself, for the routes that report on this node or change it.
    pub(crate) client: Arc<GameClient>,
    /// The public reads of the game, on this node or on another one.
    pub(crate) queries: Arc<QueryService>,
    /// Absent when the region takes no tokens of single clients.
    pub(crate) clients: Option<Arc<Authenticator>>,
    pub(crate) files: Arc<MasterFiles>,
    pub(crate) database: Arc<MasterDatabase>,
    pub(crate) hub: Arc<PublicationHub>,
}
impl RegionState {
    /// `client` and `hub` must have been built from the same configuration, and the Master workers
    /// of the region must have got the same `hub`. `tables` admits the reads of Master tables.
    pub fn new(
        settings: Settings,
        client: Arc<GameClient>,
        hub: Arc<PublicationHub>,
        tables: Gate,
    ) -> Result<Self, AppError> {
        let scope = settings.scope;
        let queries = QueryService::new(client.clone(), settings.routing)?;
        let clients = settings
            .client_auth
            .map(|auth| Authenticator::new(&auth.policy, scope.region, &auth.protected))
            .transpose()?;
        let reader = settings
            .master_database
            .map(|database| Reader::new(&database))
            .transpose()
            .map_err(|_| AppError::Config("invalid Master database read configuration"))?;
        Ok(Self {
            client,
            queries: Arc::new(queries),
            clients: clients.map(Arc::new),
            files: Arc::new(MasterFiles {
                directory: settings.master_directory,
                scope: scope.clone(),
                tables: tables.clone(),
            }),
            database: Arc::new(MasterDatabase {
                reader,
                scope: scope.clone(),
                tables,
            }),
            hub,
            scope,
        })
    }
    /// Writes the metrics of the region that change without an event. To be called before each scrape.
    pub fn record_metrics(&self) {
        self.client.record_metrics();
        self.queries.record_metrics();
    }
}

/// The snapshots that are installed on this node.
pub(crate) struct MasterFiles {
    directory: Option<PathBuf>,
    pub scope: Scope,
    pub tables: Gate,
}
impl MasterFiles {
    /// Fails when the region keeps no snapshots.
    pub fn directory(&self) -> Result<&Path, AppError> {
        self.directory.as_deref().ok_or(AppError::MasterUnavailable)
    }
}

/// The snapshots that are published to the database.
pub(crate) struct MasterDatabase {
    reader: Option<Reader>,
    pub scope: Scope,
    pub tables: Gate,
}
impl MasterDatabase {
    /// Fails when the region has no database.
    pub fn reader(&self) -> Result<&Reader, AppError> {
        self.reader.as_ref().ok_or(AppError::MasterUnavailable)
    }
}
