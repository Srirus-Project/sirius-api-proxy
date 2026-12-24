//! Which routes there are and which token opens them.

use super::support::{
    notification_policy, prepare_registry, registry_owner_config, standalone_registry_config,
    SCRAPED,
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    Router,
};
use sirius_core::region::Region;
use sirius_http::{
    health::regions::{self, Access},
    metrics,
};
use sirius_master::{
    fixtures::{registry_fixture, registry_scope},
    published::{self, PublishedManifest},
};
use sirius_testkit::{capture::logged, env::TempEnv, http::negotiated, locks::BUNDLE_TEST_LOCK};
use std::path::Path;
use tower::ServiceExt;

/// Every route of the owner. A new one belongs here.
const INTERNAL: [(&str, &str); 5] = [
    ("GET", "/updater"),
    ("POST", "/refresh"),
    ("POST", "/publish"),
    ("POST", "/sync"),
    ("GET", "/notifications"),
];

/// Every route for consumers, filled in for the snapshot in `source`.
fn public(source: &Path) -> [String; 7] {
    let document = published::manifest(source, None, registry_scope()).unwrap();
    let manifest: PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
    let (snapshot, hash) = (&manifest.snapshot, &manifest.content_sha256);
    let table = &manifest.files[0].sha256;
    [
        "/manifest".into(),
        "/bundle".into(),
        format!("/by-hash/{hash}/bundle"),
        format!("/by-hash/{hash}/manifest"),
        format!("/snapshots/{snapshot}/manifest"),
        format!("/snapshots/{snapshot}/tables/MasterFixture/{table}"),
        "/history".into(),
    ]
}
async fn status(app: &Router, method: &str, path: &str, token: &str, body: String) -> StatusCode {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn each_token_opens_its_own_routes_and_no_other() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, _input, source, _) = registry_fixture();
    let hint = serde_json::json!({
        "scope": registry_scope(), "content_sha256": "0".repeat(64)
    });
    for (regional, region) in [(false, ""), (true, "/jp")] {
        let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
        cfg.regional_paths = regional;
        cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
        let app = prepare_registry(&cfg).unwrap().router;
        for path in public(&source) {
            let path = format!("/api/v1{region}/master-data{path}");
            for (token, expected) in [("registry-read", 200), ("registry-admin", 401)] {
                let status = status(&app, "GET", &path, token, String::new()).await;
                assert_eq!(status, expected, "{token} {path}");
            }
        }
        for (method, path) in INTERNAL {
            let path = format!("/internal/v1{region}/master-data{path}");
            let accepted = if method == "GET" { 200 } else { 202 };
            for (token, expected) in [("registry-admin", accepted), ("registry-read", 401)] {
                let status = status(&app, method, &path, token, hint.to_string()).await;
                assert_eq!(status, expected, "{token} {path}");
            }
        }
        // Only the document of the process needs none.
        assert_eq!(status(&app, "GET", "/health", "", String::new()).await, 200);
    }
}

#[tokio::test]
async fn a_notifier_with_a_token_of_its_own_can_only_announce() {
    let hint = serde_json::json!({
        "scope": registry_scope(), "content_sha256": "0".repeat(64)
    });
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), "master".into());
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let notify = TempEnv::new("SIRIUS_REGISTRY_NOTIFY", "registry-notify").keep();
    for configured in [false, true] {
        let variable = configured.then(|| notify.clone());
        cfg.owner
            .as_mut()
            .unwrap()
            .internal_token_envs
            .master_notify = variable;
        let (prepared, lines) = logged(async { prepare_registry(&cfg).unwrap() }).await;
        let told = lines.iter().filter(|l| l.contains("internal_token_narrow"));
        let told: Vec<_> = told.collect();
        assert_eq!(told.len(), usize::from(configured));
        assert!(told
            .iter()
            .all(|l| l.contains("owner.internal_token_envs.master_notify")));
        assert!(!lines.concat().contains("registry-notify"));
        for (method, path) in INTERNAL {
            let opens = configured && path == "/sync";
            let full = format!("/internal/v1/master-data{path}");
            let accepted = if method == "GET" { 200 } else { 202 };
            for (token, expected) in [
                ("registry-notify", if opens { 202 } else { 401 }),
                ("registry-admin", accepted),
                ("registry-read", 401),
                ("", 401),
            ] {
                let status = status(&prepared.router, method, &full, token, hint.to_string());
                assert_eq!(status.await, expected, "{token} {path}");
            }
        }
        let public = "/api/v1/master-data/manifest";
        let status = status(
            &prepared.router,
            "GET",
            public,
            "registry-notify",
            String::new(),
        );
        assert_eq!(status.await, 401);
    }
}

#[tokio::test]
async fn the_routes_of_the_owner_can_have_an_address_of_their_own() {
    let _guard = BUNDLE_TEST_LOCK.lock().await;
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), source.clone());
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let token_env = TempEnv::new("SIRIUS_REGISTRY_METRICS", "registry-metrics").keep();
    cfg.metrics = Some(metrics::Config { token_env });
    cfg.region_health = Some(regions::Config {
        access: Access::Internal,
    });
    let one = prepare_registry(&cfg).unwrap();
    assert!(one.internal.is_none());
    let second = "127.0.0.1:9998".parse().unwrap();
    cfg.internal_listen = Some(second);
    let two = prepare_registry(&cfg).unwrap();
    let internal = two.internal.unwrap();
    assert_eq!((two.listen, internal.listen), (cfg.listen, second));

    let get = |app: &Router, path: &str, token: &str| {
        let (app, path, token) = (app.clone(), path.to_owned(), token.to_owned());
        async move { status(&app, "GET", &path, &token, String::new()).await }
    };
    for path in public(&source) {
        let path = format!("/api/v1/master-data{path}");
        assert_eq!(get(&two.router, &path, "registry-read").await, 200);
        assert_eq!(get(&internal.router, &path, "registry-read").await, 404);
    }
    let owner =
        INTERNAL.map(|(_, path)| (format!("/internal/v1/master-data{path}"), "registry-admin"));
    let monitoring = [
        ("/metrics".to_owned(), "registry-metrics"),
        ("/health/regions".to_owned(), "registry-admin"),
    ];
    for (path, token) in owner.into_iter().chain(monitoring) {
        let known = get(&one.router, &path, token).await;
        assert_ne!(known, 404, "{path}");
        assert_eq!(get(&internal.router, &path, token).await, known, "{path}");
        assert_eq!(get(&internal.router, &path, "registry-read").await, 401);
        assert_eq!(get(&two.router, &path, token).await, 404, "{path}");
    }
    for app in [&two.router, &internal.router] {
        assert_eq!(get(app, "/health", "").await, 200);
    }
}

#[tokio::test]
async fn a_registry_without_an_owner_has_no_internal_routes() {
    let mut cfg = standalone_registry_config("master".into());
    cfg.notify = Some(notification_policy("http://127.0.0.1:1".into()));
    let app = prepare_registry(&cfg).unwrap().router;
    for (method, path) in INTERNAL {
        let path = format!("/internal/v1/master-data{path}");
        let status = status(&app, method, &path, "owner-read", String::new()).await;
        assert_eq!(status, 404, "{path}");
    }
}

#[tokio::test]
async fn metrics_are_there_when_configured_and_only_for_their_token() {
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), "master".into());
    let app = prepare_registry(&cfg).unwrap().router;
    for token in ["", "registry-read", "registry-admin", "registry-metrics"] {
        let status = status(&app, "GET", "/metrics", token, String::new()).await;
        assert_eq!(status, 404, "{token}");
    }

    let token_env = TempEnv::new("SIRIUS_REGISTRY_METRICS", "registry-metrics").keep();
    cfg.metrics = Some(metrics::Config { token_env });
    cfg.http_compression = Some(sirius_http::compression::Config { enabled: true });
    let app = prepare_registry(&cfg).unwrap().router;
    let headers = [
        ("authorization", "Bearer registry-metrics"),
        ("accept-encoding", "gzip"),
    ];
    let (status_code, headers, body) = negotiated(&app, "GET", "/metrics", &headers).await;
    assert_eq!((status_code, &*body), (200, SCRAPED.as_bytes()));
    assert!(!headers.contains_key("content-encoding") && !headers.contains_key("vary"));
    for (path, token) in [
        ("/metrics", ""),
        ("/metrics", "registry-read"),
        ("/metrics", "registry-admin"),
        ("/api/v1/master-data/manifest", "registry-metrics"),
        ("/internal/v1/master-data/updater", "registry-metrics"),
    ] {
        let status = status(&app, "GET", path, token, String::new()).await;
        assert_eq!(status, 401, "{path} {token}");
    }
}

/// The routes exist, but there is nothing behind them.
#[tokio::test]
async fn an_owner_without_a_source_or_consumers_answers_not_found() {
    let hint = serde_json::json!({
        "scope": registry_scope(), "content_sha256": "0".repeat(64)
    });
    let mut cfg = registry_owner_config("http://127.0.0.1:1".into(), "master".into());
    cfg.owner.as_mut().unwrap().source = None;
    let app = prepare_registry(&cfg).unwrap().router;
    for (method, path) in INTERNAL {
        let expected = match path {
            "/updater" => 200,
            "/publish" => 202,
            _ => 404,
        };
        let path = format!("/internal/v1/master-data{path}");
        let status = status(&app, method, &path, "registry-admin", hint.to_string()).await;
        assert_eq!(status, expected, "{path}");
    }
}

#[tokio::test]
async fn a_hint_is_small_strict_and_for_the_served_scope() {
    let cfg = registry_owner_config("http://127.0.0.1:1".into(), "master".into());
    let app = prepare_registry(&cfg).unwrap().router;
    let hint = |region, hash: &str| {
        let mut scope = registry_scope();
        scope.region = region;
        serde_json::json!({"scope": scope, "content_sha256": hash}).to_string()
    };
    let valid = hint(Region::Jp, &"0".repeat(64));
    let largest = format!("{valid:<4096}");
    for (body, expected) in [
        (valid.clone(), 202),
        (largest.clone(), 202),
        (largest + " ", 413),
        (valid.replacen('{', "{\"unknown\":1,", 1), 422),
        (hint(Region::Jp, "0"), 400),
        (hint(Region::En, &"0".repeat(64)), 400),
    ] {
        let path = "/internal/v1/master-data/sync";
        let status = status(&app, "POST", path, "registry-admin", body).await;
        assert_eq!(status, expected);
    }
}
