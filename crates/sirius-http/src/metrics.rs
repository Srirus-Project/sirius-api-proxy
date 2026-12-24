//! `GET /metrics`: the metrics of the process for a monitoring system. It has a token of its own,
//! because a scraper needs nothing else from the service.
use crate::bearer;
use axum::{
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE},
        HeaderValue,
    },
    middleware,
    routing::get,
    Router,
};
use serde::Deserialize;
use sirius_core::{error::AppError, future::BoxFuture, secret::secret};
use sirius_telemetry::metrics;
use std::sync::Arc;

/// The section `metrics` of a service. Without it there is no route.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub token_env: String,
}
impl Config {
    /// Judges the text alone.
    pub fn validate(&self) -> Result<(), AppError> {
        if self.token_env.is_empty() {
            return Err(AppError::Config(
                "metrics.token_env must name an environment variable",
            ));
        }
        Ok(())
    }
    /// Reads the token. Whether something else may have the same one is for the caller to decide.
    pub fn token(&self) -> Result<String, AppError> {
        let token = secret(&self.token_env)?;
        if token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(AppError::Config(
                "the metrics token must have 1 to 4096 visible ASCII characters without spaces",
            ));
        }
        Ok(token)
    }
}

/// Answers one scrape in the text form of [`sirius_telemetry::metrics`]. It is asynchronous, because
/// some values are read behind the locks of the parts that own them.
pub type Scrape = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

/// The route. `scrape` runs only for a request with the token.
pub fn router(token: String, scrape: Scrape) -> Router {
    let headers = [
        (
            CONTENT_TYPE,
            HeaderValue::from_static(metrics::CONTENT_TYPE),
        ),
        (CACHE_CONTROL, HeaderValue::from_static("no-store")),
    ];
    let answer = move || async move { (headers, scrape().await) };
    Router::new()
        .route("/metrics", get(answer))
        .route_layer(middleware::from_fn_with_state(
            Arc::<str>::from(token),
            bearer::authorize,
        ))
}
