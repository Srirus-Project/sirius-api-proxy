//! Optional HTTPS for the local service listener; unrelated to outbound game TLS.
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use sirius_core::problems::{collect, Problems};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{server::TlsStream, TlsAcceptor};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub certificate_file: PathBuf,
    pub private_key_file: PathBuf,
    #[serde(default = "handshake_timeout")]
    pub handshake_timeout_ms: u64,
}
fn handshake_timeout() -> u64 {
    10_000
}
impl TlsConfig {
    pub fn validate(&self) -> io::Result<()> {
        collect(|problems| self.check(problems)).map_err(|_| invalid_tls())
    }
    pub fn check(&self, problems: &mut Problems) {
        for (setting, path) in [
            ("certificate_file", &self.certificate_file),
            ("private_key_file", &self.private_key_file),
        ] {
            problems.unless(!path.as_os_str().is_empty(), setting, "must not be empty");
        }
        problems.range(
            "handshake_timeout_ms",
            self.handshake_timeout_ms,
            100..=60_000,
        );
    }
    pub fn load(&self) -> io::Result<LoadedTls> {
        self.validate()?;
        let certificates = read_pem(&self.certificate_file, false)?;
        let private_key = read_pem(&self.private_key_file, true)?;
        let certs = CertificateDer::pem_slice_iter(&certificates)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| invalid_tls())?;
        if certs.is_empty() {
            return Err(invalid_tls());
        }
        let key = PrivateKeyDer::from_pem_slice(&private_key).map_err(|_| invalid_tls())?;
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| invalid_tls())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| invalid_tls())?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(LoadedTls {
            acceptor: Arc::new(config).into(),
            handshake_timeout: Duration::from_millis(self.handshake_timeout_ms),
        })
    }
}
#[derive(Clone)]
pub struct LoadedTls {
    acceptor: TlsAcceptor,
    handshake_timeout: Duration,
}
impl LoadedTls {
    pub(super) async fn handshake<S>(&self, stream: S) -> io::Result<TlsStream<S>>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        tokio::time::timeout(self.handshake_timeout, self.acceptor.accept(stream)).await?
    }
}
fn invalid_tls() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "invalid TLS certificate, private key or listener configuration",
    )
}
fn read_pem(path: &Path, private: bool) -> io::Result<Vec<u8>> {
    let file = fs::File::open(path).map_err(|_| invalid_tls())?;
    let meta = file.metadata().map_err(|_| invalid_tls())?;
    if !meta.is_file() || meta.len() > 128 * 1024 {
        return Err(invalid_tls());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Permit owner access and group read (e.g. a dedicated service group).
        if private && meta.permissions().mode() & 0o027 != 0 {
            return Err(invalid_tls());
        }
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut bytes = vec![];
    file.take(128 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid_tls())?;
    if bytes.len() > 128 * 1024 {
        return Err(invalid_tls());
    }
    Ok(bytes)
}
