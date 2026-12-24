//! Per-client tokens on the API routes.

use crate::{
    api,
    client::GameClient,
    tests::support::{
        client_auth_config, client_token, config, master_database_config, CLIENT_KEY,
        POSTGRES_TEST_LOCK,
    },
};
use hyper::Request;
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;

#[tokio::test]
async fn client_tokens_are_fail_closed_and_never_reach_internal_routes() {
    use axum::body::Body;
    let request = |path: &str, headers: &[(&str, &str)]| {
        let mut builder = Request::get(path);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Body::empty()).unwrap()
    };
    // A profile without client_auth rejects user tokens instead of ignoring them.
    let plain = api::router(
        GameClient::for_test(config()),
        "read".into(),
        "admin".into(),
    );
    let token = client_token(
        CLIENT_KEY.as_bytes(),
        json!({"alg":"HS256"}),
        json!({"uid":"u1","credential":"c1"}),
    );
    let status = |app: axum::Router, req: Request<Body>| async move {
        app.oneshot(req).await.unwrap().status()
    };
    assert_eq!(
        status(
            plain.clone(),
            request("/api/v1/regions", &[("x-sirius-token", &token)])
        )
        .await,
        401
    );
    assert_eq!(
        status(
            plain,
            request("/api/v1/regions", &[("authorization", "Bearer read")])
        )
        .await,
        200
    );
    // An unreachable user store: static bearer keeps working, bad tokens fail before any
    // database access, and a well-formed token yields 503 rather than open access.
    let mut cfg = config();
    cfg.client_auth = Some(client_auth_config(1));
    let client = GameClient::for_test(cfg);
    let app = api::router(client.clone(), "read".into(), "admin".into());
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("authorization", "Bearer read")])
        )
        .await,
        200
    );
    assert_eq!(
        status(app.clone(), request("/api/v1/regions", &[])).await,
        401
    );
    let start = std::time::Instant::now();
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("x-sirius-token", "a.b.c")])
        )
        .await,
        401
    );
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(
        status(
            app.clone(),
            request("/api/v1/regions", &[("x-sirius-token", &token)])
        )
        .await,
        503
    );
    assert_eq!(client.client_auth().unwrap().cached_entries(), 0);
    for headers in [
        vec![
            ("x-sirius-token", token.as_str()),
            ("authorization", "Bearer read"),
        ],
        vec![
            ("x-sirius-token", token.as_str()),
            ("x-sirius-token", token.as_str()),
        ],
    ] {
        assert_eq!(
            status(app.clone(), request("/api/v1/regions", &headers)).await,
            401
        );
    }
    assert_eq!(
        status(
            app,
            request("/internal/v1/protocol", &[("x-sirius-token", &token)])
        )
        .await,
        401
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL and SIRIUS_TEST_POSTGRES_PORT/PASSWORD"]
async fn client_tokens_check_credentials_region_grants_and_cache_against_postgres() {
    let _guard = POSTGRES_TEST_LOCK.lock().await;
    use axum::body::Body;
    use sqlx::Connection;
    let port = sirius_testkit::postgres::port();
    let mut database = master_database_config();
    database.port = port;
    let mut conn = sqlx::PgConnection::connect_with(&database.options().unwrap())
        .await
        .unwrap();
    for sql in [
        "DROP TABLE IF EXISTS sirius_api_user_regions",
        "DROP TABLE IF EXISTS sirius_api_users",
        "CREATE TABLE sirius_api_users (id TEXT PRIMARY KEY, credential TEXT NOT NULL, remark TEXT NOT NULL DEFAULT '')",
        "CREATE TABLE sirius_api_user_regions (user_id TEXT NOT NULL REFERENCES sirius_api_users(id) ON DELETE CASCADE, region TEXT NOT NULL, PRIMARY KEY (user_id, region))",
        "INSERT INTO sirius_api_users (id, credential) VALUES ('granted', 'secret-a'), ('elsewhere', 'secret-b')",
        "INSERT INTO sirius_api_user_regions VALUES ('granted', 'jp'), ('elsewhere', 'hk')",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
    let token = |uid: &str, credential: &str| {
        client_token(
            CLIENT_KEY.as_bytes(),
            json!({"alg":"HS256","typ":"JWT"}),
            json!({"uid":uid,"credential":credential}),
        )
    };
    let build = |cache_seconds: u64| {
        let mut cfg = config();
        let mut auth = client_auth_config(port);
        auth.cache_seconds = cache_seconds;
        cfg.client_auth = Some(auth);
        let client = GameClient::for_test(cfg);
        (
            client.clone(),
            api::router(client, "read".into(), "admin".into()),
        )
    };
    let status = |app: axum::Router, token: String| async move {
        app.oneshot(
            Request::get("/api/v1/regions")
                .header("x-sirius-token", token)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
    };
    let (client, app) = build(60);
    assert_eq!(status(app.clone(), token("granted", "secret-a")).await, 200);
    // Wrong at one place, too short, too long.
    for wrong in ["secret-x", "secret-", "secret-aa"] {
        assert_eq!(status(app.clone(), token("granted", wrong)).await, 401);
    }
    assert_eq!(status(app.clone(), token("missing", "secret-a")).await, 401);
    assert_eq!(
        status(app.clone(), token("elsewhere", "secret-b")).await,
        403
    );
    assert_eq!(client.client_auth().unwrap().cached_entries(), 1);
    // Revocation takes effect after the cache lifetime; with caching disabled, immediately.
    sqlx::query("DELETE FROM sirius_api_user_regions WHERE user_id = 'granted'")
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(status(app, token("granted", "secret-a")).await, 200);
    let (_, uncached) = build(0);
    assert_eq!(status(uncached, token("granted", "secret-a")).await, 403);
    for sql in [
        "DROP TABLE sirius_api_user_regions",
        "DROP TABLE sirius_api_users",
    ] {
        sqlx::query(sql).execute(&mut conn).await.unwrap();
    }
}
