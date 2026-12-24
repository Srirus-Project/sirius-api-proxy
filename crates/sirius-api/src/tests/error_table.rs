//! The error table: what a client reads, what a peer is told and what counts against a node.

use axum::response::IntoResponse;
use serde_json::{json, Value};
use sirius_core::{error::AppError, problems::ConfigProblem};
use sirius_http::error::ApiError;
use sirius_internal::peer::Failure;
use sirius_routing::{failure_error, target_fault};
use sirius_testkit::contracts::samples;
use std::collections::BTreeSet;

const TABLE: &str = "errors.jsonl";

/// Without a wildcard: a new variant does not compile until it is named here, and then the
/// count below asks for its row.
fn variant(error: &AppError) -> &'static str {
    match error {
        AppError::NodeUnavailable => "NodeUnavailable",
        AppError::PeerAccountUnavailable => "PeerAccountUnavailable",
        AppError::PeerIdentityMismatch => "PeerIdentityMismatch",
        AppError::UnsupportedRegionOperation => "UnsupportedRegionOperation",
        AppError::ProtocolDefinition => "ProtocolDefinition",
        AppError::Config(_) => "Config",
        AppError::Settings(_) => "Settings",
        AppError::InvalidRequest => "InvalidRequest",
        AppError::Unauthorized => "Unauthorized",
        AppError::Forbidden => "Forbidden",
        AppError::AuthUnavailable => "AuthUnavailable",
        AppError::NotFound => "NotFound",
        AppError::AccountUnavailable => "AccountUnavailable",
        AppError::UpstreamUnavailable => "UpstreamUnavailable",
        AppError::Timeout => "Timeout",
        AppError::Transport => "Transport",
        AppError::Proxy => "Proxy",
        AppError::Protocol => "Protocol",
        AppError::Grpc(_) => "Grpc",
        AppError::Maintenance(_) => "Maintenance",
        AppError::SnapshotUnavailable => "SnapshotUnavailable",
        AppError::MasterUnavailable => "MasterUnavailable",
    }
}
/// Every variant once, and gRPC 14, the only status with an HTTP answer of its own.
fn errors() -> Vec<AppError> {
    vec![
        AppError::NodeUnavailable,
        AppError::PeerAccountUnavailable,
        AppError::PeerIdentityMismatch,
        AppError::UnsupportedRegionOperation,
        AppError::ProtocolDefinition,
        AppError::Config("synthetic"),
        AppError::Settings(ConfigProblem::new("section.setting", "synthetic").into()),
        AppError::InvalidRequest,
        AppError::Unauthorized,
        AppError::Forbidden,
        AppError::AuthUnavailable,
        AppError::NotFound,
        AppError::AccountUnavailable,
        AppError::UpstreamUnavailable,
        AppError::Timeout,
        AppError::Transport,
        AppError::Proxy,
        AppError::Protocol,
        AppError::Grpc(5),
        AppError::Grpc(14),
        AppError::Maintenance(2),
        AppError::SnapshotUnavailable,
        AppError::MasterUnavailable,
    ]
}

/// One row: the HTTP answer, whether routing blames the node for it, the failure a peer
/// executor reports for it, and the error a caller makes of that failure.
async fn row(error: AppError) -> Value {
    let name = variant(&error);
    let code = error.code();
    let node_fault = target_fault(&error);
    let maintenance = matches!(error, AppError::Maintenance(_));
    let failure = Failure::from(error.clone());
    let sent = serde_json::to_value(&failure).unwrap();
    let returned = failure_error(failure, maintenance);
    let response = ApiError(error).into_response();
    let http = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["code"], code);
    json!({
        "error": name, "http": http, "body": body, "node_fault": node_fault,
        "peer_failure": sent,
        "over_peer": {"code": returned.code(), "node_fault": target_fault(&returned)},
    })
}

#[tokio::test]
async fn error_table_is_recorded_for_every_variant() {
    let expected: Vec<Value> = samples(TABLE)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let mut variants = BTreeSet::new();
    let mut actual = Vec::new();
    for error in errors() {
        variants.insert(variant(&error));
        actual.push(row(error).await);
    }
    assert_eq!(variants.len(), 22, "{variants:?}");
    let answers: Vec<_> = actual.iter().map(Value::to_string).collect();
    assert!(
        expected == actual,
        "{TABLE} differs; this build answers\n{}",
        answers.join("\n")
    );
}
