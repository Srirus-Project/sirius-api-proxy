//! What operators and the other services of the operator call: the state of this node and of its
//! workers, and the few things that they may start. Every route takes the internal token, and a route
//! with a [`Capability`] also the token for that alone.
mod accounts;
mod protocol;
mod resources;
mod status;
mod sync;

use crate::RegionState;
use axum::Router;
use sirius_http::bearer::{self, Tokens};
use sirius_internal::capability::{Capability, InternalTokens};

pub(crate) fn routes(state: &RegionState, tokens: &InternalTokens) -> Router {
    let operators = accounts::routes(state.client.clone())
        .merge(protocol::routes(state.client.clone()))
        .merge(status::routes(state.queries.clone(), state.hub.clone()));
    let mut routes = bearer::protect(operators, tokens.full().to_owned());
    for capability in Capability::ALL {
        let handler = match capability {
            Capability::ResourceRead => resources::snapshot(state.client.clone()),
            Capability::MasterNotify => sync::announced(state.hub.clone()),
        };
        let route = Router::new().route(capability.route(), handler);
        let accepted = tokens.opening(capability).map(str::to_owned);
        routes = routes.merge(bearer::protect(route, Tokens::from_iter(accepted)));
    }
    routes
}
