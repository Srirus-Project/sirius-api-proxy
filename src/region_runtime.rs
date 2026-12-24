//! Everything that the routes of one region work with, beside its workers.
use crate::{
    client::GameClient, client_auth::Authenticator, config::Config, error::AppError,
    master_admission::Gate, master_database::Reader, node_routing::QueryService,
};
use sirius_core::scope::Scope;
use sirius_master_pipeline::hub::{PublicationHub, Workers};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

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
    pub fn new(config: &Config, client: Arc<GameClient>) -> Result<Arc<Self>, AppError> {
        let queries =
            QueryService::new(client.clone(), config.node_routing.clone(), config.region)?;
        let client_auth = config
            .client_auth
            .as_ref()
            .map(|auth| {
                let protected = crate::master_notify::protected_tokens(&[config]);
                Authenticator::new(auth, config.region, &protected)
            })
            .transpose()?;
        let master_database = config
            .master_database
            .as_ref()
            .map(|database| Reader::new(&database.connection))
            .transpose()
            .map_err(|_| AppError::Config("invalid Master database read configuration"))?;
        Ok(Arc::new(Self {
            client,
            queries,
            client_auth,
            scope: config.scope(),
            master_directory: config.master_directory.clone(),
            master_database,
            table_reads: Gate::tables(),
            hub: publication_hub(config),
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
/// The hub for the Master workers that the configuration asks for.
pub(crate) fn publication_hub(config: &Config) -> Arc<PublicationHub> {
    Arc::new(PublicationHub::new(
        config.scope(),
        Workers {
            update: config.master_update.is_some(),
            sync: config.master_sync.is_some(),
            git: config.master_git.is_some(),
            database: config.master_database.is_some(),
        },
    ))
}
