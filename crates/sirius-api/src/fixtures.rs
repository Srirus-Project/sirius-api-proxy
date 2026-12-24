//! The routes of a region without the assembly of a service, for tests.

use crate::{router, RegionState, Settings};
use axum::Router;
use sirius_core::error::AppError;
use sirius_game::GameClient;
use sirius_master::admission::Gate;
use sirius_master_pipeline::hub::{PublicationHub, Workers};
use std::sync::Arc;

/// What a region is without its workers. `client` and `hub` are those of `state`.
pub struct ServedRegion {
    pub client: Arc<GameClient>,
    pub hub: Arc<PublicationHub>,
    pub state: RegionState,
}
impl ServedRegion {
    /// `workers` are those that the region reports. `tables` admits the reads of Master tables.
    pub fn new(
        settings: Settings,
        workers: Workers,
        client: Arc<GameClient>,
        tables: Gate,
    ) -> Result<Self, AppError> {
        let hub = Arc::new(PublicationHub::new(settings.scope.clone(), workers));
        Ok(Self {
            state: RegionState::new(settings, client.clone(), hub.clone(), tables)?,
            client,
            hub,
        })
    }
    /// Both groups of routes where a service with one region has them, without compression.
    pub fn router(&self, api_token: &str, internal_token: &str) -> Router {
        router::public(&self.state, "/api/v1", api_token.into(), None).merge(router::internal(
            &self.state,
            "/internal/v1",
            &internal_token.to_owned().into(),
        ))
    }
}
