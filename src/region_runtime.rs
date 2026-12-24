//! Everything that the routes of one region work with, beside its workers.
use crate::{
    client::GameClient,
    client_auth::{self, Authenticator},
    error::AppError,
    master_database::{self, Reader},
    node_routing::{self, QueryService},
};
use sirius_core::scope::Scope;
use sirius_master::admission::Gate;
use sirius_master_pipeline::hub::{PublicationHub, Workers};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// What a [`RegionRuntime`] is built from, beside the client of its game.
pub struct Settings {
    pub scope: Scope,
    /// Absent when only this node answers.
    pub routing: Option<node_routing::Settings>,
    /// Absent when the region takes no tokens of single clients.
    pub client_auth: Option<ClientAuth>,
    pub master_directory: Option<PathBuf>,
    pub master_database: Option<master_database::Config>,
    pub workers: Workers,
}
pub struct ClientAuth {
    pub policy: client_auth::Config,
    /// The other credentials of the region, from which those of `policy` must differ.
    pub protected: Vec<String>,
}

pub struct RegionRuntime {
    client: Arc<GameClient>,
    queries: QueryService,
    client_auth: Option<Authenticator>,
    scope: Scope,
    master_directory: Option<PathBuf>,
    master_database: Option<Reader>,
    /// Admission of Master table reads, shared by every region of the process.
    table_reads: Gate,
    hub: Arc<PublicationHub>,
}
impl RegionRuntime {
    /// `client` must have been built from the same configuration.
    pub fn new(settings: Settings, client: Arc<GameClient>) -> Result<Arc<Self>, AppError> {
        let queries = QueryService::new(client.clone(), settings.routing)?;
        let client_auth = settings
            .client_auth
            .map(|auth| Authenticator::new(&auth.policy, settings.scope.region, &auth.protected))
            .transpose()?;
        let master_database = settings
            .master_database
            .map(|database| Reader::new(&database))
            .transpose()
            .map_err(|_| AppError::Config("invalid Master database read configuration"))?;
        let hub = PublicationHub::new(settings.scope.clone(), settings.workers);
        Ok(Arc::new(Self {
            client,
            queries,
            client_auth,
            scope: settings.scope,
            master_directory: settings.master_directory,
            master_database,
            table_reads: Gate::tables(),
            hub: Arc::new(hub),
        }))
    }
    #[cfg(test)]
    pub(crate) fn set_test_table_gate(region: &mut Arc<Self>, gate: Gate) {
        Arc::get_mut(region).unwrap().table_reads = gate;
    }

    pub(crate) fn client(&self) -> &Arc<GameClient> {
        &self.client
    }
    /// The public reads of the game, on this node or on another one.
    pub(crate) fn queries(&self) -> &QueryService {
        &self.queries
    }
    /// Absent when the region takes no tokens of single clients.
    pub(crate) fn client_auth(&self) -> Option<&Authenticator> {
        self.client_auth.as_ref()
    }
    /// What the Master data of this region belongs to.
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }
    /// The installed snapshots, if the region keeps any.
    pub(crate) fn master_directory(&self) -> Option<&Path> {
        self.master_directory.as_deref()
    }
    /// The published snapshots, if the region has a database.
    pub(crate) fn master_database(&self) -> Option<&Reader> {
        self.master_database.as_ref()
    }
    pub(crate) fn table_reads(&self) -> &Gate {
        &self.table_reads
    }
    /// Shared with the Master workers of the region.
    pub fn hub(&self) -> &Arc<PublicationHub> {
        &self.hub
    }
}
