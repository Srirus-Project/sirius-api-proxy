//! The two groups of routes that every region has, each with the only token that it takes.
use crate::{
    auth::{authorize_public, PublicAccess},
    game, internal, master, RegionState,
};
use axum::{middleware::from_fn_with_state, Router};
use sirius_http::{bearer, compression};
use std::sync::Arc;

/// The routes that clients call. They only read. `token` is the static bearer; the tokens of single
/// clients are part of `state`.
pub fn public(
    state: &RegionState,
    prefix: &str,
    token: String,
    compression: Option<&compression::Config>,
) -> Router {
    let access = PublicAccess {
        token: token.into(),
        clients: state.clients.clone(),
    };
    let routes = game::routes(&state.queries, &state.scope)
        .merge(master::routes(&state.files, &state.database))
        .route_layer(from_fn_with_state(access, authorize_public));
    Router::new().nest(prefix, compression::wrap(routes, compression))
}

/// The routes for operators and for the other services of the operator. They are never compressed:
/// accounts, identities and player data stay as they are.
pub fn internal(state: &RegionState, prefix: &str, token: String) -> Router {
    let routes = internal::routes(state).route_layer(from_fn_with_state(
        Arc::<str>::from(token),
        bearer::authorize,
    ));
    Router::new().nest(prefix, routes)
}
