//! Pushes, credentials, proxies and time limits.

#[cfg(unix)]
use super::repositories::{adopt_local_ref, adopt_remote};
use crate::{adopt_with_options, commit_with_options, CommitPolicy, Error, Options, Remote};
#[cfg(unix)]
use crate::{commit, publish, publish_with_options};
use sirius_core::problems::collect;
use sirius_master::fixtures::{registry_fixture, registry_scope};
#[cfg(unix)]
use sirius_master::{
    fixtures::{install_plain_master, master_fixture},
    import::import_directory,
};
use sirius_testkit::env::TempEnv;
#[cfg(unix)]
use sirius_testkit::http::peer_http_server;
#[cfg(unix)]
use std::{sync::Arc, time::Duration};

#[cfg(unix)]
#[tokio::test]
async fn master_git_push_recovers_rejected_push_and_refuses_remote_ahead_before_commit() {
    use std::os::unix::fs::PermissionsExt;
    let (_source_root, input, source, _) = registry_fixture();
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let remote_path = root.path().join("remote.git");
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(&remote_path)
        .status()
        .unwrap()
        .success());
    let remote = Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(&remote_path)
            .unwrap()
            .to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    };
    let hook = remote_path.join("hooks/pre-receive");
    std::fs::write(&hook, b"#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(publish(&source, &state, registry_scope(), &remote)
        .await
        .is_err());
    let git = |repo: &std::path::Path, args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let local_repo = state.join("repository.git");
    let pending = git(&local_repo, &["rev-parse", "HEAD"]);
    std::fs::remove_file(hook).unwrap();
    let published = publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!published.changed && published.remote_verified);
    assert_eq!(published.commit, pending);
    assert_eq!(git(&local_repo, &["rev-list", "--count", "HEAD"]), "1");
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        pending
    );
    let tree = git(
        &remote_path,
        &["rev-parse", "refs/heads/master-data^{tree}"],
    );
    let ahead = git(
        &remote_path,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
            "commit-tree",
            &tree,
            "-p",
            &pending,
            "-m",
            "remote manual commit",
        ],
    );
    git(
        &remote_path,
        &["update-ref", "refs/heads/master-data", &ahead, &pending],
    );
    let (mut manifest, decoder, _) = master_fixture();
    manifest.version = "after-remote-change".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    import_directory(&input, &source, &decoder).unwrap();
    assert!(matches!(
        publish(&source, &state, registry_scope(), &remote).await,
        Err(Error::RemoteChanged)
    ));
    assert_eq!(git(&local_repo, &["rev-parse", "HEAD"]), pending);
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        ahead
    );
    // A compatible behind remote can be advanced to an existing local commit.
    git(
        &remote_path,
        &["update-ref", "refs/heads/master-data", &pending, &ahead],
    );
    let local = commit(&source, &state, registry_scope()).await.unwrap();
    let result = publish(&source, &state, registry_scope(), &remote)
        .await
        .unwrap();
    assert!(!result.changed && result.remote_verified);
    assert_eq!(result.commit, local.commit);
    assert_eq!(
        git(&remote_path, &["rev-parse", "refs/heads/master-data"]),
        local.commit
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_http_auth_is_explicit_and_redirects_are_not_followed() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move |headers: axum::http::HeaderMap| {
            let hits = hits.clone();
            async move {
                assert_eq!(headers["authorization"], "Bearer git-fixture");
                hits.fetch_add(1, Ordering::SeqCst);
                axum::http::Response::builder()
                    .status(302)
                    .header("location", "http://127.0.0.1:1/must-not-follow")
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (_root, _, source, _) = registry_fixture();
    let state = tempfile::tempdir().unwrap();
    let token = TempEnv::new("SIRIUS_GIT_TEST", "Authorization: Bearer git-fixture");
    let remote = Remote {
        proxy_url_env: None,
        url: format!("{origin}/repository.git"),
        authorization_env: Some(token.name().into()),
        allow_http: true,
        allow_file: false,
    };
    assert!(publish(
        &source,
        &state.path().join("state"),
        registry_scope(),
        &remote
    )
    .await
    .is_err());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let mut invalid = remote.clone();
    invalid.allow_http = false;
    assert!(invalid.validate().is_err());
    for url in [
        "https://user:password@example.invalid/repo",
        "ssh://example.invalid/repo",
        "https://example.invalid/repo?token=x",
        "file:///tmp/repo",
    ] {
        invalid.url = url.into();
        assert!(invalid.validate().is_err());
    }
    for value in [
        "Bearer missing-header-name",
        "Authorization: Bearer x\nInjected: value",
        "Authorization: Bearer ",
    ] {
        token.set(value);
        assert!(remote.validate().is_err());
    }
    server.abort();
}

#[test]
fn master_git_remote_settings_are_checked_without_their_variables() {
    let unset = || Some("SIRIUS_GIT_TEST_UNSET".to_owned());
    let remote = Remote {
        url: "https://git.example/repo.git".into(),
        authorization_env: unset(),
        proxy_url_env: unset(),
        allow_http: false,
        allow_file: false,
    };
    let settings = |remote: &Remote| collect(|problems| remote.check(problems));
    settings(&remote).unwrap();
    assert_eq!(
        remote.validate().unwrap_err().to_string(),
        "proxy_url_env: environment variable SIRIUS_GIT_TEST_UNSET is not set\n\
         authorization_env: environment variable SIRIUS_GIT_TEST_UNSET is not set"
    );
    let long = "A".repeat(257);
    // `GIT_` variables would change what Git itself does.
    for name in ["", "GIT_TOKEN", "WITH-DASH", &long] {
        let mut invalid = remote.clone();
        invalid.authorization_env = Some(name.into());
        assert!(settings(&invalid).is_err(), "{name}");
        let mut invalid = remote.clone();
        invalid.proxy_url_env = Some(name.into());
        assert!(settings(&invalid).is_err(), "{name}");
    }
}

#[test]
fn master_git_timeout_env_override_is_strict() {
    use std::ffi::OsStr;
    let mut options = Options::default();
    options.apply_timeout_override(None).unwrap();
    assert_eq!(options.timeout_seconds, 120);
    for (value, expected) in [("10", 10), ("600", 600), ("120", 120)] {
        options
            .apply_timeout_override(Some(OsStr::new(value)))
            .unwrap();
        assert_eq!(options.timeout_seconds, expected);
    }
    options.timeout_seconds = 75;
    for value in [
        "9", "601", "0", "", " 60", "60 ", "+60", "-60", "60s", "1e2", "0600", "060", "1000",
        "６０",
    ] {
        assert!(
            matches!(
                options.apply_timeout_override(Some(OsStr::new(value))),
                Err(Error::TimeoutConfig)
            ),
            "{value:?}"
        );
        assert_eq!(options.timeout_seconds, 75, "{value:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(matches!(
            options.apply_timeout_override(Some(OsStr::from_bytes(b"6\xff"))),
            Err(Error::TimeoutConfig)
        ));
        assert_eq!(options.timeout_seconds, 75);
    }
}

#[test]
fn master_git_remote_options_bound_low_speed_without_credentials() {
    let variable = TempEnv::new("SIRIUS_GIT_TEST", "Authorization: Bearer lowspeed-secret");
    let remote = Remote {
        url: "https://git.example/repo.git".into(),
        authorization_env: Some(variable.name().into()),
        proxy_url_env: None,
        allow_http: true,
        allow_file: false,
    };
    assert!(remote.validate().is_ok());
    let options: Vec<String> = remote
        .options()
        .into_iter()
        .map(|o| o.into_string().unwrap())
        .collect();
    for setting in ["http.lowSpeedLimit=1000", "http.lowSpeedTime=30"] {
        assert!(
            options
                .windows(2)
                .any(|pair| pair[0] == "-c" && pair[1] == setting),
            "{setting}"
        );
    }
    assert!(options
        .iter()
        .all(|o| !o.contains("lowspeed-secret") && !o.contains("Bearer")));
    let mentions: Vec<_> = options
        .iter()
        .filter(|o| o.contains(variable.name()))
        .collect();
    assert_eq!(mentions.len(), 1);
    assert!(mentions[0].starts_with("--config-env=http."));
}

#[tokio::test]
async fn master_git_invalid_timeout_fails_before_state_is_created() {
    let (root, _, source, _) = registry_fixture();
    let state = root.path().join("git");
    let options = Options {
        timeout_seconds: 5,
        ..Default::default()
    };
    let policy = CommitPolicy::default();
    assert!(matches!(
        commit_with_options(&source, &state, registry_scope(), &policy, &options).await,
        Err(Error::TimeoutConfig)
    ));
    let remote = Remote {
        url: url::Url::from_directory_path(root.path().join("remote.git"))
            .unwrap()
            .to_string(),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: false,
        allow_file: true,
    };
    let options = Options {
        timeout_seconds: 601,
        ..Default::default()
    };
    assert!(matches!(
        adopt_with_options(&state, registry_scope(), &remote, &options).await,
        Err(Error::TimeoutConfig)
    ));
    assert!(!state.exists());
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_configured_budget_bounds_stalled_remote() {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(60)).await;
                axum::http::StatusCode::SERVICE_UNAVAILABLE
            }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let (root, _, source, _) = registry_fixture();
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let state = root.path().join("git");
    let remote = Remote {
        url: format!("{origin}/repository.git"),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: true,
        allow_file: false,
    };
    let options = Options {
        timeout_seconds: 10,
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = publish_with_options(
        &source,
        &state,
        registry_scope(),
        &remote,
        &CommitPolicy::default(),
        &options,
    )
    .await;
    let elapsed = started.elapsed();
    assert!(matches!(result, Err(Error::Git)));
    // The configured 10 s budget fired: not the 120 s default and not the 30 s low-speed
    // window.
    assert!(
        elapsed >= Duration::from_secs(9) && elapsed < Duration::from_secs(25),
        "{elapsed:?}"
    );
    assert!(hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    // The remote check failed before any commit, and the state lock was released.
    assert_eq!(adopt_local_ref(&state, "master-data"), None);
    assert!(commit(&source, &state, registry_scope()).await.is_ok());
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), before);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_large_budget_publishes_and_adopts_over_file_remote() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let remote_path = root.path().join("remote.git");
    let remote = adopt_remote(&remote_path);
    install_plain_master(&source, "1.0.0", None, &[("MasterAlpha", b"[1]")]);
    // 600 s is the ceiling of `process` for one command, and is accepted.
    let options = Options {
        timeout_seconds: 600,
        ..Default::default()
    };
    let published = publish_with_options(
        &source,
        &root.path().join("git"),
        registry_scope(),
        &remote,
        &CommitPolicy::default(),
        &options,
    )
    .await
    .unwrap();
    assert!(published.changed && published.remote_verified);
    let adoption = adopt_with_options(
        &root.path().join("adopted"),
        registry_scope(),
        &remote,
        &options,
    )
    .await
    .unwrap();
    assert!(adoption.adopted);
    assert_eq!(adoption.commit, published.commit);
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_proxy_uses_connect_without_origin_authorization_or_direct_fallback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = tokio::spawn(async move {
        let mut requests = String::new();
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut header = Vec::new();
            loop {
                header.push(socket.read_u8().await.unwrap());
                assert!(header.len() < 16384);
                if header.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            requests.push_str(&String::from_utf8(header).unwrap());
            let response: &[u8] = if attempt == 0 {
                b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            socket.write_all(response).await.unwrap();
        }
        requests
    });
    let proxy_env = TempEnv::new(
        "SIRIUS_TEST_GIT_PROXY",
        format!("http://proxy-user:proxy-pass@{addr}"),
    );
    let auth_env = TempEnv::new(
        "SIRIUS_TEST_GIT_AUTH",
        "Authorization: Bearer origin-only-fixture",
    );
    let (root, _, source, _) = registry_fixture();
    let remote = Remote {
        url: "https://git.example.invalid/repository.git".into(),
        authorization_env: Some(auth_env.name().into()),
        proxy_url_env: Some(proxy_env.name().into()),
        allow_http: false,
        allow_file: false,
    };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        publish(&source, &root.path().join("git"), registry_scope(), &remote),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    let request = tokio::time::timeout(Duration::from_secs(2), proxy)
        .await
        .unwrap()
        .unwrap();
    assert!(request.starts_with("CONNECT git.example.invalid:443 HTTP/1.1\r\n"));
    assert!(request
        .to_ascii_lowercase()
        .contains("proxy-authorization: basic chjvehktdxnlcjpwcm94es1wyxnz"));
    assert!(
        !request.contains("origin-only-fixture"),
        "origin authorization must not be sent in CONNECT"
    );
    let error = result.err().unwrap().to_string();
    assert!(!error.contains("proxy-pass") && !error.contains("origin-only-fixture"));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_failed_http_proxy_never_falls_back_to_reachable_origin() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = hits.clone();
        move || {
            hits.fetch_add(1, Ordering::SeqCst);
            async { axum::http::StatusCode::SERVICE_UNAVAILABLE }
        }
    });
    let (origin, server) = peer_http_server(app).await;
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let app = axum::Router::new().fallback({
        let hits = proxy_hits.clone();
        move |uri: axum::http::Uri| {
            hits.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(uri.to_string().starts_with("http://127.0.0.1:"));
                axum::http::StatusCode::BAD_GATEWAY
            }
        }
    });
    let (proxy, proxy_server) = peer_http_server(app).await;
    let env = TempEnv::new("SIRIUS_TEST_PROXY", proxy);
    let (root, _, source, _) = registry_fixture();
    let remote = Remote {
        url: format!("{origin}/repo.git"),
        authorization_env: None,
        proxy_url_env: Some(env.name().into()),
        allow_http: true,
        allow_file: false,
    };
    assert!(
        publish(&source, &root.path().join("git"), registry_scope(), &remote)
            .await
            .is_err()
    );
    assert_eq!(proxy_hits.load(Ordering::SeqCst), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    server.abort();
    proxy_server.abort();
}

#[test]
fn master_git_proxy_configuration_rejects_invalid_addresses_and_file_remote() {
    let env = TempEnv::new("SIRIUS_TEST_PROXY_CONFIG", "");
    let mut remote = Remote {
        url: "https://git.example.invalid/repo.git".into(),
        authorization_env: None,
        proxy_url_env: Some(env.name().into()),
        allow_http: false,
        allow_file: false,
    };
    for value in [
        "http://localhost:1080",
        "https://localhost:1080",
        "socks5h://user:pass@localhost:1080",
    ] {
        env.set(value);
        assert!(remote.validate().is_ok());
    }
    for value in [
        "",
        "file:///tmp/proxy",
        "socks5://localhost",
        "http://localhost/path",
        "http://localhost?token=x",
        "http://localhost/#x",
        "http://user@localhost",
        "http://localhost\n",
    ] {
        env.set(value);
        assert!(remote.validate().is_err());
    }
    env.set("http://localhost:1080");
    remote.url = "file:///tmp/mirror.git".into();
    remote.allow_file = true;
    assert!(remote.validate().is_err());
    remote.url = "https://git.example.invalid/repo.git".into();
    remote.proxy_url_env = Some("NO_PROXY".into());
    assert!(remote.validate().is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_socks_proxy_resolves_origin_at_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert_eq!(socket.read_u8().await.unwrap(), 5);
        let n = socket.read_u8().await.unwrap();
        let mut methods = vec![0; usize::from(n)];
        socket.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&0));
        socket.write_all(&[5, 0]).await.unwrap();
        let mut header = [0; 4];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [5, 1, 0, 3]);
        let size = socket.read_u8().await.unwrap();
        let mut host = vec![0; usize::from(size)];
        socket.read_exact(&mut host).await.unwrap();
        assert_eq!(socket.read_u16().await.unwrap(), 443);
        socket
            .write_all(&[5, 2, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
        host
    });
    let env = TempEnv::new("SIRIUS_SOCKS_FIXTURE", format!("socks5h://{addr}"));
    let (root, _, source, _) = registry_fixture();
    let remote = Remote {
        url: "https://git.example.invalid/repo.git".into(),
        proxy_url_env: Some(env.name().into()),
        authorization_env: None,
        allow_http: false,
        allow_file: false,
    };
    assert!(tokio::time::timeout(
        Duration::from_secs(5),
        publish(&source, &root.path().join("git"), registry_scope(), &remote)
    )
    .await
    .unwrap()
    .is_err());
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap(),
        b"git.example.invalid"
    );
}
