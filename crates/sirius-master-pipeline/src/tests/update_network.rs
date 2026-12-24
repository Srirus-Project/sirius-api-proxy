//! Retries, proxies, TLS and deadlines of CDN downloads.

use super::support::{hub, script, update_settings, updater, with_password};
use crate::update::{MasterUpdater, UpdateError};
use sirius_master::{
    fixtures::{master_fixture, remote_master_manifest},
    store::WriterLock,
};
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    env::TempEnv,
    proxy::tunnel_proxy,
    tls::untrusted_tls_fixture,
};
use std::time::Duration;

#[tokio::test]
async fn master_network_retries_only_transient_downloads_and_keeps_integrity_failures_terminal() {
    for (status, retry) in [
        (429, true),
        (503, true),
        (403, false),
        (407, false),
        (302, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut failure = cdn_reply(vec![]);
        failure.http_status = status;
        let replies = if retry {
            vec![
                failure,
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        } else {
            vec![failure]
        };
        let cdn = cdn_fixture(replies).await;
        let target = with_password(&cdn.url);
        let mut settings = update_settings(&cdn.url, root.path());
        settings.policy.network.attempts = 3;
        settings.policy.network.retry_delay_ms = 1;
        let (updater, _) = updater(settings, vec![Ok(target.clone()), Ok(target)]);
        let result = updater.update_once().await;
        assert_eq!(result.is_ok(), retry, "status {status}");
        assert_eq!(
            cdn.received.lock().unwrap().len(),
            if retry { 3 } else { 1 }
        );
        assert_eq!(root.path().join("CURRENT").exists(), retry);
    }
    let root = tempfile::tempdir().unwrap();
    let mut bad = master_fixture().2.to_vec();
    bad[33] ^= 1;
    let cdn = cdn_fixture(vec![cdn_reply(remote_master_manifest()), cdn_reply(bad)]).await;
    let mut settings = update_settings(&cdn.url, root.path());
    settings.policy.network.attempts = 3;
    let (updater, _) = updater(settings, vec![Ok(with_password(&cdn.url))]);
    assert!(updater.update_once().await.is_err());
    assert_eq!(cdn.received.lock().unwrap().len(), 2);
    assert!(!root.path().join("CURRENT").exists());
}

#[tokio::test]
async fn master_request_timeout_retries_but_whole_update_deadline_bounds_backoff() {
    for whole_deadline in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut delayed = cdn_reply(remote_master_manifest());
        delayed.delay = Duration::from_secs(2);
        let mut unavailable = cdn_reply(vec![]);
        unavailable.http_status = 503;
        let cdn = cdn_fixture(if whole_deadline {
            vec![unavailable]
        } else {
            vec![
                delayed,
                cdn_reply(remote_master_manifest()),
                cdn_reply(master_fixture().2.to_vec()),
            ]
        })
        .await;
        let target = with_password(&cdn.url);
        let mut settings = update_settings(&cdn.url, root.path());
        let network = &mut settings.policy.network;
        network.request_timeout_ms = 100;
        network.attempts = 3;
        network.retry_delay_ms = 1;
        if whole_deadline {
            network.update_timeout_seconds = 1;
            network.retry_delay_ms = 5000;
        }
        let (updater, _) = updater(settings, vec![Ok(target.clone()), Ok(target)]);
        let result = tokio::time::timeout(Duration::from_secs(3), updater.update_once())
            .await
            .unwrap();
        if whole_deadline {
            assert!(matches!(result, Err(UpdateError::Timeout)));
        } else {
            assert!(result.is_ok());
        }
        assert_eq!(
            cdn.received.lock().unwrap().len(),
            if whole_deadline { 1 } else { 3 }
        );
        assert_eq!(root.path().join("CURRENT").exists(), !whole_deadline);
        assert!(WriterLock::acquire(root.path()).is_ok());
    }
}

#[tokio::test]
async fn master_proxy_and_origin_tls_reject_untrusted_certificates() {
    for proxy_tls in [false, true] {
        let (url, rejected) = untrusted_tls_fixture().await;
        let root = tempfile::tempdir().unwrap();
        let direct = cdn_fixture(vec![]).await;
        let tunnel = tunnel_proxy(b"HTTP/1.1 200 OK\r\n\r\n".to_vec(), true, Duration::ZERO).await;
        let (origin, proxy) = if proxy_tls {
            (&direct.url, &url)
        } else {
            (&url, &tunnel.url)
        };
        let proxy = TempEnv::new("MASTER_TLS_PROXY", proxy);
        let mut settings = update_settings(origin, root.path());
        settings.policy.network.proxy_url_env = Some(proxy.name().into());
        let (updater, _) = updater(settings, vec![Ok(with_password(origin))]);
        assert!(updater.update_once().await.is_err());
        assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
            .await
            .unwrap()
            .unwrap());
        assert!(direct.received.lock().unwrap().is_empty());
        for request in tunnel.seen.lock().unwrap().iter() {
            assert!(request.starts_with("CONNECT "));
            assert!(!request.to_lowercase().contains("authorization:"));
        }
    }
}

#[tokio::test]
async fn master_update_deadline_includes_waiting_for_another_update() {
    let root = tempfile::tempdir().unwrap();
    let mut delayed = cdn_reply(remote_master_manifest());
    delayed.delay = Duration::from_secs(3);
    let cdn = cdn_fixture(vec![delayed.clone(), delayed]).await;
    let target = with_password(&cdn.url);
    let mut settings = update_settings(&cdn.url, root.path());
    settings.policy.network.update_timeout_seconds = 1;
    let (updater, _) = updater(settings, vec![Ok(target.clone()), Ok(target)]);
    let first = updater.clone();
    let first = tokio::spawn(async move { first.update_once().await });
    tokio::time::timeout(Duration::from_secs(1), async {
        while cdn.received.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let second = tokio::time::timeout(Duration::from_millis(1500), updater.update_once())
        .await
        .unwrap();
    assert!(matches!(second, Err(UpdateError::Timeout)));
    assert!(matches!(first.await.unwrap(), Err(UpdateError::Timeout)));
    assert!(!root.path().join("CURRENT").exists());
    assert!(WriterLock::acquire(root.path()).is_ok());
}

#[tokio::test]
async fn master_proxy_invalid_secrets_fail_before_any_network_request() {
    let root = tempfile::tempdir().unwrap();
    let cdn = cdn_fixture(vec![]).await;
    let proxy = TempEnv::new("MASTER_INVALID_PROXY", "");
    let construct = || {
        let mut settings = update_settings(&cdn.url, root.path());
        settings.policy.network.proxy_url_env = Some(proxy.name().into());
        // The game would be asked by a pass, not by the constructor.
        MasterUpdater::new(settings, script(vec![]), hub())
    };
    for value in [
        "http://user:private-password@localhost",
        "https://localhost/path",
        "socks5://localhost",
        "https://localhost/?private-token",
        "https://localhost/#private-token",
    ] {
        proxy.set(value);
        let error = construct().err().unwrap().to_string();
        assert_eq!(error, "Master updater configuration is invalid");
    }
    std::env::remove_var(proxy.name());
    assert!(construct().is_err());
    assert!(cdn.received.lock().unwrap().is_empty());
}
