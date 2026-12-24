//! The listener and its limits. The clients are in memory and the clock is paused: it jumps to the
//! next deadline as soon as nobody has anything to do. So the tests use the real limits, count the
//! seconds exactly and take no time.

mod accept;
mod limits;
mod stop;

use super::{connection::Connections, LoadedTls, TlsConfig};
use axum::{body::Body, routing::get, Router};
use bytes::Bytes;
use futures::{stream, StreamExt};
use http_body_util::{BodyExt, Empty};
use hyper::{
    body::Incoming,
    client::conn::{http1, http2},
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::{pem::PemObject, CertificateDer};
use sirius_testkit::tls::{listener_files, LISTENER_CERT};
use std::{convert::Infallible, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream},
    sync::watch,
    task::JoinHandle,
    time::{sleep, Instant},
};

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// Larger than every buffer and HTTP/2 window on the way to a client.
const LARGE: usize = 8 * 1024 * 1024;

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

fn router() -> Router {
    let large = Bytes::from(vec![b'x'; LARGE]);
    Router::new()
        .route("/", get(|| async { "ok" }))
        .route("/long", get(long_download))
        .route("/large", get(move || async { large }))
}
/// Takes 1,000 seconds, and nothing happens for longer than any limit: until the answer begins and
/// between its four parts.
async fn long_download() -> Body {
    sleep(seconds(200)).await;
    let parts = stream::iter(["a", "b", "c", "d"]).then(|part| async move {
        sleep(seconds(200)).await;
        Ok::<_, Infallible>(part)
    });
    Body::from_stream(parts)
}

/// The server side of one connection.
struct Served {
    task: JoinHandle<()>,
    stop: watch::Sender<bool>,
    since: Instant,
}
impl Served {
    /// The seconds from the start of the connection until the server let go of it.
    async fn ended(self) -> u64 {
        let hour = tokio::time::timeout(seconds(3_600), self.task);
        hour.await.expect("the connection is still open").unwrap();
        self.since.elapsed().as_secs()
    }
}

/// Connects a client that has done nothing yet.
fn connect(tls: bool) -> (DuplexStream, Served) {
    let tls = tls.then(|| {
        let directory = tempfile::tempdir().unwrap();
        let (certificate_file, private_key_file) = listener_files(directory.path());
        let config = TlsConfig {
            certificate_file,
            private_key_file,
            handshake_timeout_ms: 10_000,
        };
        config.load().unwrap()
    });
    connect_to(router(), tls)
}
fn connect_to(router: Router, tls: Option<LoadedTls>) -> (DuplexStream, Served) {
    let connections = Connections::new(router, tls);
    let (client, server) = tokio::io::duplex(4 * 1024);
    let (stop, stopping) = watch::channel(false);
    let peer = ([192, 0, 2, 1], 50_000).into();
    let served = Served {
        task: tokio::spawn(async move { connections.serve(server, peer, stopping).await }),
        stop,
        since: Instant::now(),
    };
    (client, served)
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<S: AsyncRead + AsyncWrite + Send + Unpin> Stream for S {}

/// How a client speaks to the listener.
#[derive(Clone, Copy, Debug)]
struct Way {
    tls: bool,
    http2: bool,
}
const HTTP1: Way = Way {
    tls: false,
    http2: false,
};
const HTTPS1: Way = Way {
    tls: true,
    http2: false,
};
/// Without TLS, by prior knowledge.
const HTTP2: Way = Way {
    tls: false,
    http2: true,
};
const HTTPS2: Way = Way {
    tls: true,
    http2: true,
};
const WAYS: [Way; 4] = [HTTP1, HTTPS1, HTTP2, HTTPS2];

impl Way {
    /// Connects and does the TLS handshake, if there is one, but no more.
    async fn connect(self) -> (Box<dyn Stream>, Served) {
        let (stream, served) = connect(self.tls);
        if !self.tls {
            return (Box::new(stream), served);
        }
        let mut roots = rustls::RootCertStore::empty();
        let certificate = CertificateDer::from_pem_slice(LISTENER_CERT).unwrap();
        roots.add(certificate).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let protocol: &[u8] = if self.http2 { b"h2" } else { b"http/1.1" };
        config.alpn_protocols = vec![protocol.to_vec()];
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let name = "localhost".try_into().unwrap();
        let stream = connector.connect(name, stream).await.unwrap();
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(protocol));
        (Box::new(stream), served)
    }
    /// A complete client, which also answers PING.
    async fn client(self) -> (Client, Served) {
        let (stream, served) = self.connect().await;
        let stream = TokioIo::new(stream);
        let client = if self.http2 {
            let (client, connection) = http2::handshake(TokioExecutor::new(), stream)
                .await
                .unwrap();
            tokio::spawn(connection);
            Client::Two(client)
        } else {
            let (client, connection) = http1::handshake(stream).await.unwrap();
            tokio::spawn(connection);
            Client::One(client)
        };
        (client, served)
    }
}

enum Client {
    One(http1::SendRequest<Empty<Bytes>>),
    Two(http2::SendRequest<Empty<Bytes>>),
}
impl Client {
    async fn get(&mut self, path: &str) -> hyper::Result<Response<Incoming>> {
        let request = Request::get(format!("http://localhost{path}"))
            .header("host", "localhost")
            .body(Empty::new())
            .unwrap();
        match self {
            Self::One(client) => {
                client.ready().await?;
                client.send_request(request).await
            }
            Self::Two(client) => {
                client.ready().await?;
                client.send_request(request).await
            }
        }
    }
}
async fn body(response: Response<Incoming>) -> Bytes {
    assert_eq!(response.status(), 200);
    response.into_body().collect().await.unwrap().to_bytes()
}

/// Begins HTTP/2 by hand, so that nothing answers a PING. With a request for the long download, or
/// without any.
async fn begin_http2(stream: &mut (impl AsyncWrite + Unpin), request: bool) {
    stream.write_all(PREFACE).await.unwrap();
    // Empty SETTINGS.
    stream
        .write_all(&[0, 0, 0, 4, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    if request {
        // HEADERS that open stream 1 and end it: GET, http, :path "/long", :authority "x".
        let headers = b"\x00\x00\x0c\x01\x05\x00\x00\x00\x01\x82\x86\x04\x05/long\x41\x01x";
        stream.write_all(headers).await.unwrap();
    }
}
