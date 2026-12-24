//! What tells the log lines of one request from those of another: an identity of our own and the
//! template of the route, never the path itself. It does not depend on the access log, which uses the
//! same values when it is on.
use axum::{
    extract::{MatchedPath, Request},
    middleware::{self, Next},
    Router,
};
use std::sync::Arc;
use tracing::Instrument;

/// The identity of a request. The first layer that asks for it makes it, so every layer and every
/// handler of the request sees the same. A value that the caller sends is never used.
#[derive(Clone)]
pub(crate) struct RequestId(Arc<str>);
impl RequestId {
    pub(crate) fn of(request: &mut Request) -> Self {
        let new = || Self(uuid::Uuid::new_v4().to_string().into());
        request.extensions_mut().get_or_insert_with(new).clone()
    }
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}
/// The template of the route that takes the request, with the names of its parameters instead of their
/// values.
pub(crate) fn route(request: &Request) -> &str {
    let matched = request.extensions().get::<MatchedPath>();
    matched.map_or("<unmatched>", MatchedPath::as_str)
}

/// Handles every request in a span with its identity and its route, also one that no route takes. Goes
/// around everything else that belongs to the service.
pub(crate) fn wrap(router: Router) -> Router {
    router.layer(middleware::from_fn(|mut request: Request, next: Next| {
        let id = RequestId::of(&mut request);
        let span =
            tracing::info_span!("request", request_id = id.as_str(), route = route(&request));
        next.run(request).instrument(span)
    }))
}
/// Names the region in what the routes of `router` write to the log. The router must have a route.
pub(crate) fn in_region(router: Router, region: &'static str) -> Router {
    router.route_layer(middleware::from_fn(move |request: Request, next: Next| {
        next.run(request)
            .instrument(tracing::info_span!("region", region))
    }))
}
