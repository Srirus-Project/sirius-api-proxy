//! Login secrets stay out of logs, status documents and errors.

use crate::{
    api,
    client::GameClient,
    region::Region,
    routes::WHOAMI,
    tests::support::{
        body, count,
        global::env,
        sdk::{ACCESS_KEY, APP_KEY, ID_TOKEN, REFRESHED_ID_TOKEN, UDID, UID, UNITY_ID},
    },
};
use hyper::Request;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[tokio::test]
async fn secrets_never_reach_logs_status_or_errors() {
    use tracing_subscriber::fmt::MakeWriter;
    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buffer {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl<'a> MakeWriter<'a> for Buffer {
        type Writer = Buffer;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }
    let buffer = Buffer::default();
    // Everything the application log would write, and more: every level and every field.
    let filter = crate::application_log::CRATES.map(|name| format!("{name}=trace"));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter.join(","))
        .with_writer(buffer.clone())
        .finish();
    // With a single registered dispatcher, tracing-core computes callsite interest from the
    // registering thread's default only, so a parallel test could cache "never" for these
    // callsites. A second live dispatcher makes interest consider every dispatcher.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let _default = tracing::subscriber::set_default(subscriber);
    let e = env(Region::Hk).await;
    let c = GameClient::for_test(e.cfg.clone());
    let app = api::router(c.clone(), "api".into(), "internal".into());
    let mut outputs = Vec::new();
    let get = |path: &'static str, token: &'static str| {
        let app = app.clone();
        async move {
            let response = app
                .oneshot(
                    Request::get(path)
                        .header("authorization", format!("Bearer {token}"))
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            body(response).await.to_string()
        }
    };
    outputs.push(get("/internal/v1/account/player-data", "internal").await);
    e.script
        .call_errors
        .lock()
        .unwrap()
        .push_back((16, "TOKEN_ILLEGAL"));
    outputs.push(get("/internal/v1/account/player-data", "internal").await);
    outputs.push(get("/internal/v1/accounts", "internal").await);
    e.script
        .login_errors
        .lock()
        .unwrap()
        .push_back((7, "BAN_ACCOUNT"));
    outputs.push(get("/api/v1/players/by-profile-id/5", "api").await);
    outputs.push(get("/internal/v1/accounts", "internal").await);
    outputs.push(get("/api/v1/system", "api").await);
    outputs.push(
        c.verify_global_account("hk-guest", false)
            .await
            .map_or_else(|e| e.to_string(), |v| v.to_string()),
    );
    let logs = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("Global PlayerLogin succeeded"), "{logs}");
    assert!(logs.contains("BAN_ACCOUNT"), "{logs}");
    let joined = outputs.join("\n");
    assert!(joined.contains("BAN_ACCOUNT"), "{joined}");
    for secret in [
        UID,
        ACCESS_KEY,
        ID_TOKEN,
        REFRESHED_ID_TOKEN,
        UDID,
        UNITY_ID,
        APP_KEY,
        "SECRETCRED",
        "PLAYERID",
        "SECRET-upstream-message",
    ] {
        assert!(!logs.contains(secret), "log leaks {secret}");
        assert!(!joined.contains(secret), "output leaks {secret}: {joined}");
    }
    // Player data itself is a private internal response; it carries no login secrets.
    assert_eq!(count(&e.f, WHOAMI), 0);
}
