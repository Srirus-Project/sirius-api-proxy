//! What operators and the other services of the operator call: the state of this node and of its
//! workers, and the few things that they may start.
mod accounts;
mod protocol;
mod resources;
mod status;
mod sync;

use crate::RegionState;
use axum::Router;

pub(crate) fn routes(state: &RegionState) -> Router {
    accounts::routes(state.client.clone())
        .merge(protocol::routes(state.client.clone()))
        .merge(resources::routes(state.client.clone()))
        .merge(status::routes(state.queries.clone(), state.hub.clone()))
        .merge(sync::routes(state.hub.clone()))
}
