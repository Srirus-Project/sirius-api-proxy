//! Public reads of the game, on this node or on another one.
mod queries;
mod rankings;
mod regions;

use axum::Router;
use sirius_core::scope::Scope;
use sirius_routing::QueryService;
use std::sync::Arc;

pub(crate) fn routes(queries: &Arc<QueryService>, scope: &Scope) -> Router {
    queries::routes(queries.clone())
        .merge(rankings::routes(queries.clone()))
        .merge(regions::routes(queries.clone(), scope))
}
