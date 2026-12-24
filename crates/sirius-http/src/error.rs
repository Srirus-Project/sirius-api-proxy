//! Errors as HTTP answers: one JSON shape with a stable code for every failure.
use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use sirius_core::error::AppError;

/// The error type of request handlers. It exists because `AppError` belongs to a crate that knows
/// no HTTP server; `?` and `into()` convert.
#[derive(Debug)]
pub struct ApiError(pub AppError);
impl From<AppError> for ApiError {
    fn from(error: AppError) -> Self {
        Self(error)
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let Self(error) = self;
        let status = match error {
            AppError::PeerIdentityMismatch => StatusCode::CONFLICT,
            AppError::UnsupportedRegionOperation => StatusCode::NOT_IMPLEMENTED,
            AppError::InvalidRequest => StatusCode::BAD_REQUEST,
            AppError::ProtocolDefinition => StatusCode::UNPROCESSABLE_ENTITY,
            AppError::Unauthorized => StatusCode::UNAUTHORIZED,
            AppError::Forbidden => StatusCode::FORBIDDEN,
            AppError::NotFound => StatusCode::NOT_FOUND,
            AppError::NodeUnavailable
            | AppError::PeerAccountUnavailable
            | AppError::AccountUnavailable
            | AppError::UpstreamUnavailable
            | AppError::SnapshotUnavailable
            | AppError::MasterUnavailable
            | AppError::AuthUnavailable
            | AppError::Maintenance(_)
            | AppError::Grpc(14) => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Timeout => StatusCode::GATEWAY_TIMEOUT,
            AppError::Config(_)
            | AppError::Settings(_)
            | AppError::Transport
            | AppError::Proxy
            | AppError::Protocol
            | AppError::Grpc(_) => StatusCode::BAD_GATEWAY,
        };
        // Never echo raw upstream messages: they can contain account/CDN secrets.
        let mut body = json!({"error": error.to_string(), "code": error.code()});
        if let AppError::Grpc(grpc_status) | AppError::Maintenance(grpc_status) = error {
            body["grpc_status"] = grpc_status.into();
        }
        (status, Json(body)).into_response()
    }
}
/// Gives framework-generated client errors (extractor rejections, unknown routes, wrong
/// methods, body limits) the same `{error, code}` JSON as handler errors. Status and headers
/// such as `Allow` are kept; the plain-text detail is dropped because it can echo input.
pub fn json_client_errors(router: axum::Router) -> axum::Router {
    router.layer(axum::middleware::map_response(json_client_error))
}
async fn json_client_error(response: Response) -> Response {
    use axum::http::header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE};
    let (error, code) = match response.status() {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
            ("invalid request", "invalid_request")
        }
        StatusCode::NOT_FOUND => ("not found", "not_found"),
        StatusCode::METHOD_NOT_ALLOWED => ("method not allowed", "method_not_allowed"),
        StatusCode::PAYLOAD_TOO_LARGE => ("request body too large", "payload_too_large"),
        StatusCode::UNSUPPORTED_MEDIA_TYPE => ("unsupported media type", "unsupported_media_type"),
        _ => return response,
    };
    let json = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if json {
        return response;
    }
    let (mut parts, _) = response.into_parts();
    parts.headers.remove(CONTENT_TYPE);
    parts.headers.remove(CONTENT_LENGTH);
    // The replacement body is plain JSON, never the encoded original.
    parts.headers.remove(CONTENT_ENCODING);
    let body = Json(json!({"error": error, "code": code})).into_response();
    let (body_parts, body) = body.into_parts();
    parts.headers.extend(body_parts.headers);
    Response::from_parts(parts, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use serde_json::Value;

    #[test]
    fn every_error_has_a_stable_code_and_json_body() {
        let cases = [
            (AppError::NotFound, 404, "not_found"),
            (AppError::InvalidRequest, 400, "invalid_request"),
            (AppError::AccountUnavailable, 503, "account_unavailable"),
            (AppError::UpstreamUnavailable, 503, "upstream_unavailable"),
            (AppError::Maintenance(2), 503, "maintenance"),
            (AppError::Grpc(2), 502, "upstream_grpc"),
            (AppError::Grpc(14), 503, "upstream_grpc"),
            (AppError::Timeout, 504, "upstream_timeout"),
            (AppError::Config("x"), 502, "invalid_configuration"),
        ];
        for (error, status, code) in cases {
            let response = ApiError::from(error).into_response();
            assert_eq!(response.status(), status);
            let bytes = futures::executor::block_on(response.into_body().collect())
                .unwrap()
                .to_bytes();
            let value: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value["code"], code);
            assert!(value["error"].is_string());
            assert_eq!(
                value.get("grpc_status").is_some(),
                code.starts_with("upstream_grpc") || code == "maintenance"
            );
        }
    }
}
