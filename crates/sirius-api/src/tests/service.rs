//! Authorization, errors, maintenance and protocol administration.

use super::support::{
    api_region, body, client, config, copy_protocol_bundle, empty_profile_reply, fixture,
    idle_region, maintenance_reply, master_sync_config, pool_config, region_around, registry_scope,
    unavailable_reply, Reply,
};
use crate::router;
use axum::http::Request;
use serde_json::json;
use sirius_core::{
    error::AppError,
    rpc::{PROFILE, VERSION},
};
use sirius_http::{compression, error::json_client_errors};
use tower::ServiceExt;

#[tokio::test]
async fn trailer_only_maintenance_is_observed_without_secret_or_message_leak() {
    let mut reply = Reply::version().header("x-sirius-cred", "must-not-leak");
    reply.bytes.clear();
    reply.trailers.insert("grpc-status", "2".parse().unwrap());
    reply
        .trailers
        .insert("grpc-message", "secret%20must-not-leak".parse().unwrap());
    reply
        .trailers
        .insert("x-sirius-error-code", "UNDER_MAINTENANCE".parse().unwrap());
    let f = fixture(vec![reply]).await;
    let app = api_region(&f, config()).router("api", "internal");
    let r = app
        .oneshot(
            Request::get("/api/v1/system")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let value = body(r).await;
    assert_eq!(value["status"], "unavailable");
    assert_eq!(value["observation"]["maintenance"], true);
    assert!(!value.to_string().contains("must-not-leak"));
}

#[tokio::test]
async fn proto_reload_errors_keep_previous_schema_and_auth_is_internal_only() {
    let directory = copy_protocol_bundle();
    let mut cfg = config();
    cfg.game.protocol_directory = directory.path().into();
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, cfg.clone());
    let original = c.protocol_status().unwrap();
    let file = directory
        .path()
        .join("proto/app/masterdata/masterdata_service.proto");
    let source = std::fs::read_to_string(&file).unwrap();
    for candidate in [
        "not valid protobuf".into(),
        source.replace("string version = 1;", "string version = 9;"),
        source.replace("string version = 1;", "int64 version = 1;"),
        source.replace(
            "skip_authentication) = true",
            "skip_authentication) = false",
        ),
        source.replace(
            "returns (.app.masterdata.VersionResponse)",
            "returns (stream .app.masterdata.VersionResponse)",
        ),
        source.replace("rpc Version (", "rpc Renamed ("),
        format!("{source}\nimport \"../private.proto\";"),
    ] {
        std::fs::write(&file, candidate).unwrap();
        assert!(c.reload_protocol().await.is_err());
        assert_eq!(c.protocol_status().unwrap().sha256, original.sha256);
        assert_eq!(c.protocol_status().unwrap().codec, "native");
    }
    // Nested response fields are part of the compatibility boundary too.
    std::fs::write(&file, &source).unwrap();
    let nested = directory.path().join("proto/entity/player_profile.proto");
    let nested_source = std::fs::read_to_string(&nested).unwrap();
    std::fs::write(
        &nested,
        nested_source.replace("int64 profile_id = 6;", "string profile_id = 6;"),
    )
    .unwrap();
    assert!(c.reload_protocol().await.is_err());
    assert_eq!(c.protocol_status().unwrap().sha256, original.sha256);
    assert_eq!(c.protocol_status().unwrap().codec, "native");
    std::fs::write(&nested, nested_source).unwrap();
    std::fs::write(&file, "invalid protobuf").unwrap();
    // Runtime continues to use the old in-memory schema even with invalid files on disk.
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
    let app = region_around(&cfg, c).router("api", "internal");
    for (path, method, token, status) in [
        ("/internal/v1/protocol", "GET", "internal", 200),
        ("/internal/v1/protocol/reload", "POST", "api", 401),
        ("/internal/other/protocol/reload", "POST", "internal", 404),
        ("/internal/v1/protocol/reload", "GET", "internal", 405),
        ("/internal/v1/protocol/reload", "POST", "internal", 422),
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
        assert_eq!(response.status().as_u16(), status);
        if status == 422 {
            let value = body(response).await;
            assert!(!value.to_string().contains("private.proto"));
        }
    }
    assert_eq!(f.received.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn maintenance_answers_503_with_a_code_and_never_penalizes_accounts() {
    let f = fixture(vec![maintenance_reply("2")]).await;
    let app = api_region(&f, config()).router("api", "internal");
    let r = app
        .oneshot(
            Request::get("/api/v1/announcements")
                .header("authorization", "Bearer api")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let value = body(r).await;
    assert_eq!(
        value,
        json!({"error":"game is under maintenance","code":"maintenance","grpc_status":2})
    );
    assert_eq!(f.received.lock().unwrap().len(), 1);

    // gRPC 14 with the maintenance code does not count toward the cooldown threshold.
    let mut cfg = pool_config();
    cfg.game.accounts.truncate(1);
    cfg.game.account_pool.failure_threshold = 1;
    cfg.game.account_pool.cooldown_seconds = 60;
    let f = fixture(vec![
        Reply::version(),
        maintenance_reply("14"),
        empty_profile_reply(),
        unavailable_reply(),
    ])
    .await;
    let c = client(&f, cfg);
    c.call(VERSION, json!({})).await.unwrap();
    assert!(matches!(
        c.call(PROFILE, json!({"playerProfileId":"1"})).await,
        Err(AppError::Maintenance(14))
    ));
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 0);
    c.call(PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    // Plain gRPC 14 still cools the account down.
    assert!(matches!(
        c.call(PROFILE, json!({"playerProfileId":"1"})).await,
        Err(AppError::Grpc(14))
    ));
    assert_eq!(
        c.account_status().unwrap()["accounts"][0]["consecutive_failures"],
        1
    );
    assert!(matches!(
        c.call(PROFILE, json!({"playerProfileId":"1"})).await,
        Err(AppError::AccountUnavailable)
    ));
}

#[tokio::test]
async fn framework_client_errors_are_json_without_echoing_input() {
    let f = fixture(vec![]).await;
    let app = json_client_errors(api_region(&f, config()).router("api", "internal"));
    let send = |request: Request<axum::body::Body>| app.clone().oneshot(request);
    let r = send(
        Request::get("/api/v1/no-such-route")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(
        body(r).await,
        json!({"error":"not found","code":"not_found"})
    );
    let r = send(
        Request::post("/api/v1/system")
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 405);
    assert!(r.headers().contains_key("allow"));
    assert_eq!(body(r).await["code"], "method_not_allowed");
    let r = send(
        Request::get("/api/v1/announcements?tab=secret-echo")
            .header("authorization", "Bearer api")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 400);
    let value = body(r).await;
    assert_eq!(
        value,
        json!({"error":"invalid request","code":"invalid_request"})
    );
    // Handler errors are already JSON and pass through unchanged.
    let r = send(
        Request::get("/api/v1/system")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 401);
    assert_eq!(body(r).await["code"], "unauthorized");
}

#[tokio::test]
async fn no_request_body_decompression() {
    use std::io::Write;
    let gzip = |bytes: &[u8]| {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    };
    let cfg = master_sync_config(
        "http://127.0.0.1:9".into(),
        tempfile::tempdir().unwrap().keep(),
    );
    let state = idle_region(&cfg).state;
    let compression = compression::Config { enabled: true };
    let public = router::public(&state, "/api/v1", "api".into(), Some(&compression));
    let internal = router::internal(&state, "/internal/v1", &"internal".to_owned().into());
    let app = json_client_errors(public.merge(internal));
    let hint =
        serde_json::to_vec(&json!({"scope":registry_scope(),"content_sha256":"0".repeat(64)}))
            .unwrap();
    let bomb = gzip(&vec![b' '; 1024 * 1024]);
    assert!(bomb.len() < 4096);
    let send = |body: Vec<u8>, encoded: bool| {
        let mut request = Request::post("/internal/v1/master-data/sync")
            .header("authorization", "Bearer internal")
            .header("content-type", "application/json");
        if encoded {
            request = request.header("content-encoding", "gzip");
        }
        app.clone()
            .oneshot(request.body(axum::body::Body::from(body)).unwrap())
    };
    // The plain hint is accepted; its gzip form and a small bomb are never inflated.
    assert_eq!(send(hint.clone(), false).await.unwrap().status(), 202);
    for encoded in [gzip(&hint), bomb] {
        let response = send(encoded, true).await.unwrap();
        assert_eq!(response.status(), 400);
        assert!(response.headers().get("content-encoding").is_none());
        assert_eq!(body(response).await["code"], "invalid_request");
    }
}
