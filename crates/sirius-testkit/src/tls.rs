//! Certificates, keys and a TLS endpoint. `tests/fixtures` says how they were made.

use crate::files::write_private_bytes;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// The certificate of a listener on `localhost` and 127.0.0.1.
pub const LISTENER_CERT: &[u8] = include_bytes!("../../../tests/fixtures/listener-cert.pem");
pub const LISTENER_KEY: &[u8] = include_bytes!("../../../tests/fixtures/listener-key.pem");
/// A certificate that does not belong to [`LISTENER_KEY`].
pub const OTHER_LISTENER_CERT: &[u8] =
    include_bytes!("../../../tests/fixtures/listener-other-cert.pem");

/// Writes the certificate and the key of a listener to `directory` and answers their paths.
pub fn listener_files(directory: &Path) -> (PathBuf, PathBuf) {
    let (certificate, key) = (directory.join("cert.pem"), directory.join("key.pem"));
    std::fs::write(&certificate, LISTENER_CERT).unwrap();
    write_private_bytes(&key, LISTENER_KEY);
    (certificate, key)
}

/// Accepts one connection with a certificate that no client trusts. The task tells whether the
/// client refused it.
pub async fn untrusted_tls_fixture() -> (String, tokio::task::JoinHandle<bool>) {
    let cert = rustls::pki_types::CertificateDer::from(
        include_bytes!("../../../tests/fixtures/untrusted-localhost.der").to_vec(),
    );
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(
        include_bytes!("../../../tests/fixtures/untrusted-localhost-key.der").to_vec(),
    );
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key.into())
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(server))
            .accept(stream)
            .await
            .is_err()
    });
    (url, task)
}
