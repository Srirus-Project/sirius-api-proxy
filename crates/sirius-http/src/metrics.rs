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
use sirius_core::{
    error::AppError,
    future::BoxFuture,
    problems::{collect, setting_secret, ConfigProblem, Problems},
    secret::SecretError,
};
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
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        problems.unless(
            !self.token_env.is_empty(),
            "token_env",
            "must name an environment variable",
        );
    }
    /// Reads the token. Whether something else may have the same one is for the caller to decide.
    pub fn token(&self) -> Result<String, ConfigProblem> {
        let token = setting_secret("token_env", &self.token_env)?;
        if token.len() > 4096 || !token.bytes().all(|b| b.is_ascii_graphic()) {
            let rule = "must hold 1 to 4096 visible ASCII characters without spaces";
            let error = SecretError::refused(&self.token_env, rule);
            return Err(ConfigProblem::new("token_env", error.to_string()));
        }
        Ok(token)
    }
}

/// Answers one scrape in the text form of [`sirius_telemetry::metrics`]. It is asynchronous, because
/// some values are read behind the locks of the parts that own them.
pub type Scrape = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

/// The route. `scrape` runs only for a request with the token.
pub fn router(token: String, scrape: Scrape) -> Router {
    ::metrics::describe_counter!(bearer::CHECKS, "Checks of a bearer token by their result.");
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
