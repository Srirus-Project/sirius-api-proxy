//! Listener, access log, compression and client token settings.

use serde_json::Value;

pub(crate) fn listener_tls_config(root: &std::path::Path) -> crate::server::TlsConfig {
    let cert = root.join("cert.pem");
    let key = root.join("key.pem");
    std::fs::write(
        &cert,
        include_bytes!("../../../../tests/fixtures/listener-cert.pem"),
    )
    .unwrap();
    std::fs::write(
        &key,
        include_bytes!("../../../../tests/fixtures/listener-key.pem"),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    crate::server::TlsConfig {
        certificate_file: cert,
        private_key_file: key,
        handshake_timeout_ms: 100,
    }
}

pub(crate) fn access_log_config(path: std::path::PathBuf) -> crate::access_log::Config {
    crate::access_log::Config {
        output: crate::access_log::Output::File {
            path,
            rotation: crate::access_log::Rotation::Never,
            max_files: 7,
        },
        trusted_proxies: vec![
            "127.0.0.0/8".into(),
            "10.0.0.0/8".into(),
            "::1/128".into(),
            "fd00::/8".into(),
        ],
        ..Default::default()
    }
}

pub(crate) fn client_token(key: &[u8], header: Value, claims: Value) -> String {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let signed = format!(
        "{}.{}",
        b64.encode(serde_json::to_vec(&header).unwrap()),
        b64.encode(serde_json::to_vec(&claims).unwrap())
    );
    let signature = crate::client_auth::hmac_sha256(key, signed.as_bytes());
    format!("{signed}.{}", b64.encode(signature))
}

pub(crate) const CLIENT_KEY: &str = "client-signing-key-0123456789abcdef";

pub(crate) fn client_auth_config(port: u16) -> crate::client_auth::Config {
    let key = format!("SIRIUS_CLIENT_KEY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&key, CLIENT_KEY);
    let password = format!("SIRIUS_CLIENT_DB_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(
        &password,
        std::env::var("SIRIUS_TEST_POSTGRES_PASSWORD").unwrap_or_else(|_| "unused-db-pass".into()),
    );
    crate::client_auth::Config {
        signing_key_env: key,
        cache_seconds: 60,
        cache_entries: 16,
        database: crate::client_auth::Database {
            host: "127.0.0.1".into(),
            port,
            database: "sirius_test".into(),
            username: "postgres".into(),
            password_env: password,
            root_certificate: None,
            plaintext_loopback: true,
            timeout_seconds: 2,
            max_connections: 2,
        },
    }
}

pub(crate) fn compression_on() -> Option<crate::http_compression::Config> {
    Some(crate::http_compression::Config { enabled: true })
}
