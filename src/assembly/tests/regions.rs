//! Routes and isolation of a multi-region deployment.

use crate::{
    assembly::{
        fixtures::{client, peer_executor_app},
        prepare_registry,
    },
    config::{
        fixtures::{access_log_config, config, regional_config, standalone_registry_config},
        DeploymentConfig, MultiConfig,
    },
};
use http_body_util::BodyExt;
use hyper::Request;
use serde_json::{json, Value};
use sirius_core::{region::Region, rpc::VERSION};
use sirius_game::GameClient;
use sirius_http::{compression, error::json_client_errors};
use sirius_internal::executor::LocalExecutor;
use sirius_master::fixtures::{global_scope, master_fixture, registry_fixture};
use sirius_testkit::{
    game_server::fixture,
    http::{body, conditional_get, get_json},
    peer::peer_request,
    protocol::{copy_protocol_bundle, edit_version_proto},
};
use std::collections::BTreeMap;
use tower::ServiceExt;

#[tokio::test]
async fn regional_routes_isolate_authorization_protocol_reload_and_capabilities() {
    let bundle = copy_protocol_bundle();
    let dispatch_state = tempfile::tempdir().unwrap();
    let mut configs = BTreeMap::new();
    for region in [Region::Jp, Region::Hk, Region::En, Region::Kr] {
        let mut c = regional_config(region);
        if region == Region::Jp {
            c.protocol_directory = Some(bundle.path().into());
            let token_env = format!("SIRIUS_DISPATCH_TEST_{}", uuid::Uuid::new_v4().simple());
            std::env::set_var(&token_env, "dispatch-only-token");
            c.asset_dispatch = Some(sirius_dispatch::config::Config {
                state_directory: dispatch_state.path().join("jp"),
                interval_seconds: 10,
                request_timeout_ms: 1000,
                history_capacity: 10,
                targets: vec![sirius_dispatch::config::Target {
                    user_agent: None,
                    origin: "http://127.0.0.1:9".into(),
                    token_env,
                    allow_http: true,
                    profile: "full".into(),
                    profile_revision: "1".into(),
                    require_full_catalog: true,
                    require_full_export: true,
                    require_publication: false,
                }],
            });
        }
        configs.insert(region.name().into(), c);
    }
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: configs,
    }));
    assert!(deployment.single().is_err());
    // Keep the prepared (not yet running) dispatch worker alive: its status is `pending`.
    let prepared = deployment.prepare().unwrap();
    let app = prepared.router.clone();
    async fn request(app: &axum::Router, path: &str, token: &str, method: &str) -> (u16, Value) {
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
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
    let (status, health) = request(&app, "/health", "", "GET").await;
    assert_eq!(status, 200);
    assert_eq!(health["service"], "sirius-api-proxy");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    let (_, again) = request(&app, "/health", "", "GET").await;
    assert!(again["uptime_secs"].as_u64().unwrap() >= health["uptime_secs"].as_u64().unwrap());
    for region in [Region::Jp, Region::Hk, Region::En, Region::Kr] {
        let n = region.name();
        let (status, body) = request(
            &app,
            &format!("/api/v1/{n}/regions"),
            &format!("public-{n}"),
            "GET",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["selected"], n);
        for entry in body["regions"].as_array().unwrap() {
            assert_eq!(entry["master_data"], entry["region"] != "cn");
        }
        let (status, body) = request(
            &app,
            &format!("/internal/v1/{n}/protocol"),
            &format!("internal-{n}"),
            "GET",
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(body["family"], region.family().name());
        assert_eq!(body["generation"], 1);
        assert_eq!(
            request(
                &app,
                &format!("/internal/v1/{n}/protocol"),
                &format!("public-{n}"),
                "GET"
            )
            .await
            .0,
            401
        );
        if region != Region::Jp {
            assert_eq!(
                request(&app, &format!("/api/v1/{n}/regions"), "public-jp", "GET")
                    .await
                    .0,
                401
            );
            assert_eq!(
                request(
                    &app,
                    &format!("/internal/v1/{n}/protocol"),
                    "internal-jp",
                    "GET"
                )
                .await
                .0,
                401
            );
            assert_eq!(
                request(
                    &app,
                    &format!("/api/v1/{n}/players/by-profile-id/123"),
                    &format!("public-{n}"),
                    "GET"
                )
                .await
                .0,
                // Supported on Global, but this region has no account configured.
                503
            );
        }
    }
    for path in [
        "/api/v1/regions",
        "/api/v1/cn/regions",
        "/api/v1/global/regions",
    ] {
        assert_eq!(request(&app, path, "public-jp", "GET").await.0, 404);
    }
    edit_version_proto(
        bundle.path(),
        "string version = 1;",
        "string version = 1;\n string extra = 2;",
    );
    let (status, body) = request(
        &app,
        "/internal/v1/jp/protocol/reload",
        "internal-jp",
        "POST",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(body["generation"], 2);
    assert_eq!(body["codec"], "dynamic");
    for region in ["hk", "en", "kr"] {
        let (_, body) = request(
            &app,
            &format!("/internal/v1/{region}/protocol"),
            &format!("internal-{region}"),
            "GET",
        )
        .await;
        assert_eq!(body["generation"], 1);
        assert_eq!(body["codec"], "native");
    }
    let path = "/internal/v1/jp/asset-dispatch/status";
    let (status, body) = request(&app, path, "internal-jp", "GET").await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "pending");
    for token in ["public-jp", "internal-hk"] {
        assert_eq!(request(&app, path, token, "GET").await.0, 401);
    }
    let (status, _) = request(
        &app,
        "/internal/v1/hk/asset-dispatch/status",
        "internal-hk",
        "GET",
    )
    .await;
    assert_eq!(status, 404);
    drop(prepared);
}

/// Sends every request shape a single-region executor rejects before dispatch and returns the
/// statuses it answered.
async fn peer_rejection_statuses(
    app: axum::Router,
    token: &str,
    identity: sirius_internal::peer::Identity,
) -> std::collections::BTreeSet<u16> {
    let path = "/internal/v1/peer/query";
    let bearer = format!("Bearer {token}");
    let valid = peer_request(identity.clone(), json!({"type":"version"}));
    let with = |key: &str, value: Value| {
        let mut request = valid.clone();
        request[key] = value;
        serde_json::to_vec(&request).unwrap()
    };
    let operation =
        |operation: Value| serde_json::to_vec(&peer_request(identity.clone(), operation)).unwrap();
    let json_bytes = serde_json::to_vec(&valid).unwrap();
    let mut oversized = valid.clone();
    oversized["operation"]["padding"] = json!("X".repeat(17000));
    let auth = Some(bearer.as_str());
    let cases = vec![
        ("POST", path, None, true, json_bytes.clone(), 401),
        (
            "POST",
            path,
            Some("Bearer wrong"),
            true,
            json_bytes.clone(),
            401,
        ),
        ("GET", path, auth, false, vec![], 405),
        (
            "POST",
            "/internal/v1/jp/peer/query",
            auth,
            true,
            json_bytes.clone(),
            404,
        ),
        (
            "POST",
            "/internal/v1/peer/other",
            auth,
            true,
            json_bytes.clone(),
            404,
        ),
        ("POST", path, auth, false, json_bytes.clone(), 415),
        ("POST", path, auth, true, b"{\"request_id\":".to_vec(), 400),
        (
            "POST",
            path,
            auth,
            true,
            with("request_id", json!("not-a-uuid")),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            with(
                "request_id",
                json!(uuid::Uuid::new_v4().simple().to_string()),
            ),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"profile","profile_id":0})),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"announcements","tab":3})),
            400,
        ),
        (
            "POST",
            path,
            auth,
            true,
            with("extra", json!("SECRET-INPUT")),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"rpc","path":VERSION})),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            operation(json!({"type":"profile","profile_id":"SECRET-INPUT"})),
            422,
        ),
        (
            "POST",
            path,
            auth,
            true,
            serde_json::to_vec(&oversized).unwrap(),
            413,
        ),
    ];
    let mut statuses = std::collections::BTreeSet::new();
    for (method, uri, authorization, json_type, bytes, expected) in cases {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        if json_type {
            request = request.header("content-type", "application/json");
        }
        let response = app
            .clone()
            .oneshot(request.body(axum::body::Body::from(bytes)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{method} {uri}");
        let value = body(response).await;
        assert!(value["code"].is_string());
        assert!(!value.to_string().contains("SECRET"));
        statuses.insert(expected);
    }
    statuses
}

#[tokio::test]
async fn peer_executor_non_200_statuses_occur_only_before_dispatch() {
    use sirius_internal::peer::client::PRE_DISPATCH_STATUSES;
    let expected = PRE_DISPATCH_STATUSES
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let directory = tempfile::tempdir().unwrap();
    let f = fixture(vec![]).await;
    let c = client(&f, config());
    let observed = peer_rejection_statuses(
        peer_executor_app(c.clone(), directory.path()),
        "peer",
        c.identity().unwrap(),
    )
    .await;
    // The constant and the executor cannot drift apart.
    assert_eq!(observed, expected);
    assert!(f.received.lock().unwrap().is_empty());

    // The deployed router, with the access log and compression enabled, answers the same.
    let mut cfg = regional_config(Region::Jp);
    let name = format!("SIRIUS_TEST_PEER_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, "dedicated-peer");
    cfg.peer_token_env = Some(name);
    cfg.access_log = Some(access_log_config(directory.path().join("deployed.log")));
    cfg.http_compression = Some(compression::Config { enabled: true });
    let identity = GameClient::new(cfg.game_settings())
        .unwrap()
        .identity()
        .unwrap();
    let app = json_client_errors(
        DeploymentConfig::Single(Box::new(cfg))
            .prepare()
            .unwrap()
            .router,
    );
    assert_eq!(
        peer_rejection_statuses(app, "dedicated-peer", identity).await,
        expected
    );
}

#[tokio::test]
async fn master_current_conditional_read_works_on_regional_routes() {
    let (_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let directory = tempfile::tempdir().unwrap();
    let master = directory.path().join("hk");
    sirius_master::import::import_directory_for_region(&input, &master, &decoder, None, Region::Hk)
        .unwrap();
    let mut hk = regional_config(Region::Hk);
    hk.master_directory = Some(master);
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::from([("hk".into(), hk)]),
    }));
    let app = deployment.prepare().unwrap().router;
    let path = "/api/v1/hk/master-data/tables/MasterFixture";
    let (status, headers, _) = conditional_get(&app, path, "public-hk", None).await;
    assert_eq!(status, 200);
    let etag = headers["etag"].to_str().unwrap().to_owned();
    let (status, headers, bytes) = conditional_get(&app, path, "public-hk", Some(&etag)).await;
    assert_eq!(status, 304);
    assert!(bytes.is_empty());
    assert_eq!(headers["cache-control"], "private, no-cache");
}

#[tokio::test]
async fn hk_routes_serve_hk_and_alias_paths_are_not_found() {
    let deployment = DeploymentConfig::Multi(Box::new(MultiConfig {
        logging: None,
        tls: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        regions: BTreeMap::from([("hk".into(), regional_config(Region::Hk))]),
    }));
    let app = deployment.prepare().unwrap().router;
    let (status, body) = get_json(&app, "/api/v1/hk/regions", "public-hk").await;
    assert_eq!(status, 200);
    assert_eq!(body["selected"], "hk");
    let text = body.to_string();
    assert!(text.contains("\"hk\"") && !text.contains("tw"), "{text}");
    let (status, body) = get_json(&app, "/internal/v1/hk/protocol", "internal-hk").await;
    assert_eq!(status, 200, "{body}");
    for (path, token) in [
        ("/api/v1/tw/regions", "public-hk"),
        ("/api/v1/tw/system", "public-hk"),
        ("/api/v1/tw/master-data/manifest", "public-hk"),
        ("/internal/v1/tw/protocol", "internal-hk"),
    ] {
        assert_eq!(get_json(&app, path, token).await.0, 404, "{path}");
    }
    // The standalone registry's regional paths use hk only.
    let (_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let directory = tempfile::tempdir().unwrap();
    let master = directory.path().join("hk");
    sirius_master::import::import_directory_for_region(&input, &master, &decoder, None, Region::Hk)
        .unwrap();
    let mut registry_cfg = standalone_registry_config(master);
    registry_cfg.scope = global_scope(Region::Hk);
    registry_cfg.regional_paths = true;
    let registry = prepare_registry(&registry_cfg).unwrap().router;
    let (status, body) = get_json(&registry, "/api/v1/hk/master-data/manifest", "owner-read").await;
    assert_eq!(status, 200);
    assert_eq!(body["scope"]["region"], "hk");
    assert!(!body.to_string().contains("\"tw\""));
    assert_eq!(
        get_json(&registry, "/api/v1/tw/master-data/manifest", "owner-read")
            .await
            .0,
        404
    );
}
