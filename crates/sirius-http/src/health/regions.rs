//! `GET /health/regions`: whether every region can do its work.
//!
//! It is for a monitoring system and not for a load balancer. The answer is always 200, because a
//! region that waits for a new client version is no reason to restart the process. What the document
//! says is decided elsewhere; here is the route and who may ask.
use crate::{
    bearer::{self, Tokens},
    endpoints::Routes,
};
use axum::{
    http::{header::CACHE_CONTROL, HeaderValue},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{future::Future, mem};

/// The section `region_health` of a service. Without it there is no route.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub access: Access,
}
/// Who may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Public,
    /// Whoever has an internal token of the service.
    Internal,
}

impl Config {
    /// Adds the route that answers with `document` to those of a service. `internal` are the tokens
    /// that open it where not everybody may ask.
    pub fn open<D, F>(
        self,
        routes: &mut Routes,
        document: impl Fn() -> F + Clone + Send + Sync + 'static,
        internal: Tokens,
    ) where
        D: Serialize,
        F: Future<Output = D> + Send,
    {
        let (group, tokens) = match self.access {
            Access::Public => (&mut routes.everywhere, None),
            Access::Internal => (&mut routes.internal, Some(internal)),
        };
        *group = mem::take(group).merge(router(document, tokens));
    }
}
/// The route that answers with `document`. Without `tokens` everybody may ask.
pub fn router<D, F>(
    document: impl Fn() -> F + Clone + Send + Sync + 'static,
    tokens: Option<Tokens>,
) -> Router
where
    D: Serialize,
    F: Future<Output = D> + Send,
{
    let answer = move || async move {
        let headers = [(CACHE_CONTROL, HeaderValue::from_static("no-store"))];
        (headers, Json(document().await)).into_response()
    };
    let routes = Router::new().route("/health/regions", get(answer));
    match tokens {
        Some(tokens) => bearer::protect(routes, tokens),
        None => routes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sirius_testkit::http::{get_json, negotiated};

    #[tokio::test]
    async fn the_document_is_the_answer_and_nobody_keeps_it() {
        let app = router(|| async { json!({"status":"degraded"}) }, None);
        let (status, headers, body) = negotiated(&app, "GET", "/health/regions", &[]).await;
        assert_eq!(status, 200);
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, br#"{"status":"degraded"}"#);
    }

    #[tokio::test]
    async fn tokens_close_the_route() {
        let tokens = Tokens::from_iter(["one".to_owned(), "two".to_owned()]);
        let app = router(|| async { json!({}) }, Some(tokens));
        for (token, expected) in [("one", 200), ("two", 200), ("three", 401), ("", 401)] {
            let (status, _) = get_json(&app, "/health/regions", token).await;
            assert_eq!(status, expected, "{token}");
        }
    }

    #[test]
    fn the_section_names_who_may_ask() {
        let access = |text| yaml_serde::from_str::<Config>(text).map(|c| c.access).ok();
        assert_eq!(access("access: public"), Some(Access::Public));
        assert_eq!(access("access: internal"), Some(Access::Internal));
        for refused in ["{}", "access: everybody", "access: public\npublic: true"] {
            assert_eq!(access(refused), None, "{refused}");
        }
    }
}
