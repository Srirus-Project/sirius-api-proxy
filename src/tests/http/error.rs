//! Status codes and JSON bodies of errors.

use crate::error::AppError;
use http_body_util::BodyExt;
use serde_json::Value;

#[test]
fn every_error_has_a_stable_code_and_json_body() {
    use axum::response::IntoResponse;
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
        let response = error.into_response();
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
