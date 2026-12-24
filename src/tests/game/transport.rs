//! Keepalive, CONNECT proxies and TLS on the way to the game.

use super::proxy_policy;
use crate::{
    client::{GameClient, VERSION},
    config::Config,
    error::AppError,
    tests::support::{
        account_config, blackhole_relay, client, config, empty_profile_reply, fixture,
        tunnel_proxy, unavailable_reply, untrusted_tls_fixture, BlackholeRelay, Reply,
    },
};
use serde_json::json;
use std::time::Duration;

fn keepalive_config(target: &BlackholeRelay, interval_ms: u64, timeout_ms: u64) -> Config {
    let mut cfg = config();
    cfg.endpoint = target.url.clone();
    cfg.upstream.timeout_ms = timeout_ms;
    cfg.upstream.http2_keepalive_interval_ms = Some(interval_ms);
    if interval_ms != 0 {
        cfg.upstream.http2_keepalive_timeout_ms = Some(1_000);
    }
    cfg.upstream.validate().unwrap();
    cfg
}

#[tokio::test]
async fn upstream_http2_keepalive_detects_blackholed_connection_before_deadline() {
    let f = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let c = GameClient::for_test(keepalive_config(&relay, 1_000, 10_000).game_settings());
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 1);
    relay.freeze();
    let started = std::time::Instant::now();
    // A missed PING acknowledgement closes the connection: a transport failure (502), not the
    // deadline's 504.
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(started.elapsed() < Duration::from_millis(3_500));
    // The dead connection left the pool; the next call reconnects.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 2);
    assert_eq!(f.received.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn keepalive_failure_retries_only_verified_anonymous_reads() {
    let f = fixture(vec![Reply::version(), Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let mut cfg = keepalive_config(&relay, 1_000, 10_000);
    cfg.upstream.anonymous_attempts = 2;
    cfg.upstream.retry_delay_ms = 1;
    let c = GameClient::for_test(cfg.game_settings());
    c.call(VERSION, json!({})).await.unwrap();
    relay.freeze();
    // The retry runs on a fresh connection inside the same logical call.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 2);
    assert_eq!(f.received.lock().unwrap().len(), 2);

    let f = fixture(vec![Reply::version(), empty_profile_reply()]).await;
    let relay = blackhole_relay(&f.url).await;
    let mut cfg = account_config();
    cfg.endpoint = relay.url.clone();
    cfg.upstream = keepalive_config(&relay, 1_000, 10_000).upstream;
    cfg.upstream.anonymous_attempts = 2;
    let c = GameClient::for_test(cfg.game_settings());
    let profile = || c.call(crate::client::PROFILE, json!({"playerProfileId":"1"}));
    profile().await.unwrap();
    relay.freeze();
    assert!(matches!(profile().await, Err(AppError::Transport)));
    // Authenticated calls are never replayed.
    assert_eq!(relay.accepts(), 1);
    assert_eq!(f.received.lock().unwrap().len(), 2);
    let status = c.account_status().unwrap();
    assert_eq!(status["accounts"][0]["consecutive_failures"], 1);
    assert_eq!(status["accounts"][0]["disabled"], false);
}

#[tokio::test]
async fn keepalive_does_not_ping_idle_connections_or_kill_slow_live_replies() {
    let mut slow = Reply::version();
    slow.delay = Duration::from_millis(2_500);
    let f = fixture(vec![Reply::version(), slow]).await;
    let relay = blackhole_relay(&f.url).await;
    let c = GameClient::for_test(keepalive_config(&relay, 1_000, 10_000).game_settings());
    c.call(VERSION, json!({})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let sent = relay.sent();
    // Longer than interval + acknowledgement timeout: an idle connection is left alone.
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    assert_eq!(relay.sent(), sent);
    // A live connection acknowledges PINGs, so a slow reply is not cut off.
    c.call(VERSION, json!({})).await.unwrap();
    assert_eq!(relay.accepts(), 1);
    assert!(relay.sent() > sent);
}

#[tokio::test]
async fn keepalive_disabled_keeps_previous_behaviour() {
    let f = fixture(vec![Reply::version()]).await;
    let relay = blackhole_relay(&f.url).await;
    let cfg = keepalive_config(&relay, 0, 1_500);
    assert!(cfg.upstream.http2_keepalive().is_none());
    let c = GameClient::for_test(cfg.game_settings());
    c.call(VERSION, json!({})).await.unwrap();
    relay.freeze();
    let started = std::time::Instant::now();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
    assert!(started.elapsed() >= Duration::from_millis(1_400));
}

#[tokio::test]
async fn default_keepalive_client_completes_calls() {
    // Guards the mandatory hyper timer: keepalive without one panics on the first connection.
    let cfg = config();
    assert_eq!(
        cfg.upstream.http2_keepalive(),
        Some((Duration::from_secs(10), Duration::from_secs(5)))
    );
    let f = fixture(vec![Reply::version()]).await;
    let c = client(&f, cfg);
    assert_eq!(
        c.call(VERSION, json!({})).await.unwrap()["version"],
        "master-fixture"
    );
}

#[tokio::test]
async fn connect_proxy_preserves_http2_trailers_and_separates_proxy_and_account_headers() {
    let proxy = tunnel_proxy(
        b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 Connection established\r\n\r\n".to_vec(),
        true,
        Duration::ZERO,
    )
    .await;
    let f = fixture(vec![
        Reply::version(),
        empty_profile_reply(),
        unavailable_reply(),
    ])
    .await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    let auth = format!("PROXY_AUTH_{}", uuid::Uuid::new_v4().simple());
    let id = format!("PROXY_PLAYER_{}", uuid::Uuid::new_v4().simple());
    let key = format!("{id}_KEY");
    std::env::set_var(&auth, "Basic synthetic-proxy-only");
    std::env::set_var(&id, "fixture-player");
    std::env::set_var(&key, "fixture-account-secret");
    cfg.upstream.proxy_authorization_env = Some(auth);
    cfg.player_id_env = Some(id);
    cfg.player_credential_env = Some(key);
    let c = client(&f, cfg);
    c.call(sirius_core::rpc::PROFILE, json!({"playerProfileId":"1"}))
        .await
        .unwrap();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Grpc(14))
    ));
    let tunnels = proxy.seen.lock().unwrap();
    assert_eq!(tunnels.len(), 1, "HTTP/2 connection should be reused");
    assert!(tunnels[0].starts_with(&format!(
        "CONNECT {} HTTP/1.1\r\n",
        f.url.strip_prefix("http://").unwrap()
    )));
    assert!(tunnels[0].contains("Proxy-Authorization: Basic synthetic-proxy-only\r\n"));
    assert!(!tunnels[0].contains("fixture-account-secret"));
    let seen = f.received.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[1].1["x-player-credential"], "fixture-account-secret");
    assert!(seen
        .iter()
        .all(|r| !r.1.contains_key("proxy-authorization")));
}

#[tokio::test]
async fn failed_proxy_never_falls_back_to_origin_and_handshake_is_bounded() {
    for response in [
        b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n".to_vec(),
        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1\r\n\r\n".to_vec(),
        b"HTTP/1.1 101 Switching Protocols\r\n\r\n".to_vec(),
        b"NOT HTTP\r\n\r\n".to_vec(),
        [
            b"HTTP/1.1 200 OK\r\nX: ".to_vec(),
            vec![b'x'; 16384],
            b"\r\n\r\n".to_vec(),
        ]
        .concat(),
    ] {
        let f = fixture(vec![]).await;
        let proxy = tunnel_proxy(response, false, Duration::ZERO).await;
        let mut cfg = config();
        cfg.upstream = proxy_policy(&proxy.url);
        cfg.upstream.anonymous_attempts = 3;
        assert!(matches!(
            client(&f, cfg).call(VERSION, json!({})).await,
            Err(AppError::Proxy)
        ));
        assert_eq!(proxy.seen.lock().unwrap().len(), 1);
        assert!(f.received.lock().unwrap().is_empty());
    }
    let f = fixture(vec![]).await;
    let proxy = tunnel_proxy(vec![], false, Duration::from_secs(1)).await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    cfg.upstream.connect_timeout_ms = 100;
    let result = tokio::time::timeout(
        Duration::from_millis(800),
        client(&f, cfg).call(VERSION, json!({})),
    )
    .await
    .unwrap();
    assert!(matches!(result, Err(AppError::Transport)));
    assert!(f.received.lock().unwrap().is_empty());
    let mut cfg = config();
    cfg.upstream = proxy_policy(&proxy.url);
    cfg.upstream.timeout_ms = 100;
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Timeout)
    ));
}

#[tokio::test]
async fn independent_clients_use_only_their_configured_proxy() {
    let first = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let second = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let f = fixture(vec![Reply::version(), Reply::version(), Reply::version()]).await;
    for proxy in [Some(&first), Some(&second), None] {
        let mut cfg = config();
        if let Some(proxy) = proxy {
            cfg.upstream = proxy_policy(&proxy.url);
        }
        client(&f, cfg).call(VERSION, json!({})).await.unwrap();
    }
    assert_eq!(first.seen.lock().unwrap().len(), 1);
    assert_eq!(second.seen.lock().unwrap().len(), 1);
    assert_eq!(f.received.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn proxy_and_origin_tls_both_reject_untrusted_certificates() {
    // A proxy's TLS certificate must be checked before any CONNECT credentials.
    let (url, rejected) = untrusted_tls_fixture().await;
    let f = fixture(vec![]).await;
    let mut cfg = config();
    cfg.upstream = proxy_policy(&url);
    assert!(matches!(
        client(&f, cfg).call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    assert!(f.received.lock().unwrap().is_empty());
    // Origin TLS remains enabled after a successful plaintext proxy tunnel.
    let (url, rejected) = untrusted_tls_fixture().await;
    let proxy = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
    let mut cfg = config();
    cfg.endpoint = url;
    cfg.upstream = proxy_policy(&proxy.url);
    let c = GameClient::new(cfg.game_settings()).unwrap();
    assert!(matches!(
        c.call(VERSION, json!({})).await,
        Err(AppError::Transport)
    ));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    assert_eq!(proxy.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn origin_tls_handshake_obeys_connection_timeout() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config();
    cfg.endpoint = format!("https://{}", listener.local_addr().unwrap());
    cfg.upstream.connect_timeout_ms = 100;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 22); // TLS handshake record.
        tokio::time::sleep(Duration::from_secs(2)).await;
    });
    let c = GameClient::new(cfg.game_settings()).unwrap();
    let result = tokio::time::timeout(Duration::from_millis(800), c.call(VERSION, json!({})))
        .await
        .unwrap();
    assert!(matches!(result, Err(AppError::Transport)));
    server.abort();
    let _ = server.await;
}
