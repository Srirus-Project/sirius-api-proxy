//! Account administration after the game has refused an account.

use super::support::{client, empty_profile_reply, fixture, pool_config, region_around, Reply};
use axum::http::Request;
use serde_json::json;
use sirius_core::{
    error::AppError,
    rpc::{PROFILE, WHOAMI},
};
use tower::ServiceExt;

#[tokio::test]
async fn pool_disables_failed_auth_without_replaying_request_or_changing_private_identity() {
    let mut denied = empty_profile_reply();
    denied.trailers.insert("grpc-status", "16".parse().unwrap());
    let f = fixture(vec![Reply::version(), denied, empty_profile_reply()]).await;
    let c = client(&f, pool_config());
    assert!(matches!(
        c.call(PROFILE, json!({"playerProfileId":"1"})).await,
        Err(AppError::Grpc(16))
    ));
    assert_eq!(f.received.lock().unwrap().len(), 2); // no failover retry
    assert_eq!(c.account_status().unwrap()["accounts"][0]["disabled"], true);
    assert!(matches!(
        c.call(WHOAMI, json!({})).await,
        Err(AppError::AccountUnavailable)
    ));
    c.call(PROFILE, json!({"playerProfileId":"2"}))
        .await
        .unwrap();
    assert_eq!(f.received.lock().unwrap()[2].1["x-player-id"], "player-two");
    assert!(matches!(
        c.call_account("missing", WHOAMI).await,
        Err(AppError::NotFound)
    ));
    let app = region_around(&pool_config(), c).router("public", "private");
    for (path, method, token, expected) in [
        ("/internal/v1/accounts", "GET", "public", 401),
        ("/internal/v1/accounts/reload", "POST", "public", 401),
        (
            "/internal/v1/accounts/one/player-data",
            "GET",
            "public",
            401,
        ),
        ("/internal/v1/accounts", "GET", "private", 200),
    ] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("authorization", format!("Bearer {token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
}
