//! Versioned, local-only peer reads. No generic RPC, credentials or forwarding hops.
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    middleware,
    routing::post,
    Json, Router,
};
use sirius_core::{error::AppError, rpc};
use sirius_http::{bearer, error::ApiError};
use sirius_internal::{
    executor::LocalExecutor,
    peer::{Failure, Outcome, Reply, Request},
};
use std::sync::Arc;

/// No layer that can answer one of the
/// [`PRE_DISPATCH_STATUSES`](sirius_internal::peer::client::PRE_DISPATCH_STATUSES) after the handler
/// starts (timeout, compression, admission, panic catching) may wrap this router: 1.3.0 callers
/// fail authenticated reads over on those statuses.
pub fn router(local: Arc<dyn LocalExecutor>, prefix: &str, token: String) -> Router {
    Router::new()
        .nest(
            prefix,
            Router::new()
                .route("/query", post(query))
                .layer(DefaultBodyLimit::max(16 * 1024))
                .route_layer(middleware::from_fn_with_state(
                    Arc::<str>::from(token),
                    bearer::authorize,
                )),
        )
        .with_state(local)
}
/// HTTP errors are returned only before the execution. Once it has started, every outcome must be
/// HTTP 200 with a typed `Failure`, because callers treat `PRE_DISPATCH_STATUSES` from this
/// route as proof of non-execution.
async fn query(
    State(local): State<Arc<dyn LocalExecutor>>,
    Json(request): Json<Request>,
) -> Result<(StatusCode, Json<Reply>), ApiError> {
    if uuid::Uuid::parse_str(&request.request_id).is_err() || request.request_id.len() != 36 {
        return Err(AppError::InvalidRequest.into());
    }
    let (route, _) = request.operation.rpc()?;
    let identity = local.identity()?;
    let mut maintenance = None;
    let outcome = if identity != request.identity {
        Outcome::Failure {
            kind: Failure::IdentityMismatch {},
        }
    } else {
        let protocol = request.identity.protocol_sha256.clone();
        match local.clone().run(&request.operation, Some(protocol)).await {
            Ok(mut data) => {
                rpc::strip_account_fields(route, &mut data);
                Outcome::Success { data }
            }
            Err(error) => {
                maintenance = Some(matches!(error, AppError::Maintenance(_)));
                Outcome::Failure { kind: error.into() }
            }
        }
    };
    // The shared observation may already reflect a later call; a failure's maintenance flag must
    // describe this call, because 1.2.4 callers map it to 503 `maintenance`.
    let mut observation = local.observation().await;
    if let Some(maintenance) = maintenance {
        observation.maintenance = maintenance;
    }
    // Echo requested identity to bind replies; failure does not claim acceptance.
    Ok((
        StatusCode::OK,
        Json(Reply {
            request_id: request.request_id,
            identity: request.identity,
            outcome,
            observation,
        }),
    ))
}
