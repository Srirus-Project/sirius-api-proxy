//! Behaviour the locked dependencies must have because of security advisories, and the trust store.
//!
//! A lock file that goes back to an affected release fails here, not only in an advisory check.
use bytes::Bytes;
use futures::{stream, StreamExt};
use http_body_util::{combinators::BoxBody, BodyExt, Empty, Full, StreamBody};
use hyper::{
    body::{Body, Frame, Incoming},
    client::conn::http2::SendRequest,
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use std::{
    convert::Infallible,
    future::Future,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Connection flow-control window of the hyper HTTP/2 client.
const CONNECTION_WINDOW: usize = 5 * 1024 * 1024;
/// Stays below the 2 MiB window of a single stream.
const RESPONSE: usize = 1024 * 1024;

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("timed out: {what}"))
}

/// `/endless` sends `RESPONSE` bytes and never ends the stream; every other path answers completely.
async fn respond(
    request: Request<Incoming>,
) -> Result<Response<BoxBody<Bytes, Infallible>>, Infallible> {
    let body = if request.uri().path() == "/endless" {
        const CHUNK: usize = 16 * 1024;
        let chunk = Bytes::from(vec![0; CHUNK]);
        let chunks = stream::iter(vec![chunk; RESPONSE / CHUNK]).map(|c| Ok(Frame::data(c)));
        BodyExt::boxed(StreamBody::new(chunks.chain(stream::pending())))
    } else {
        Full::new(Bytes::from(vec![0; RESPONSE])).boxed()
    };
    Ok(Response::new(body))
}

/// One HTTP/2 connection with the default windows, and the bytes its client has received.
async fn connection<B>() -> (SendRequest<B>, Arc<AtomicUsize>)
where
    B: Body<Data = Bytes, Error = Infallible> + Send + Unpin + 'static,
{
    let (client, server) = tokio::io::duplex(64 * 1024);
    tokio::spawn(
        hyper::server::conn::http2::Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(server), hyper::service::service_fn(respond)),
    );
    let received = Arc::new(AtomicUsize::new(0));
    let counter = received.clone();
    let client = tokio_util::io::InspectReader::new(client, move |bytes: &[u8]| {
        counter.fetch_add(bytes.len(), Ordering::Relaxed);
    });
    let (sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(client))
            .await
            .unwrap();
    tokio::spawn(connection);
    (sender, received)
}

/// Abandons more response DATA than the connection window holds, then completes one more call.
async fn abandon_then_call<B>(body: impl Fn() -> B)
where
    B: Body<Data = Bytes, Error = Infallible> + Send + Unpin + 'static,
{
    let (mut sender, received) = connection().await;
    let mut call = async |path: &str| {
        within("connection ready", sender.ready()).await.unwrap();
        let request = Request::post(format!("http://fixture{path}"));
        let response = sender.send_request(request.body(body()).unwrap());
        within("response headers", response).await.unwrap()
    };
    let mut abandoned = 0;
    while abandoned <= CONNECTION_WINDOW {
        let before = received.load(Ordering::Relaxed);
        let response = call("/endless").await;
        // The whole response reached this side, and nobody has read any of it.
        within("response data", async {
            while received.load(Ordering::Relaxed) - before < RESPONSE {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await;
        drop(response);
        abandoned += RESPONSE;
    }
    let complete = call("/complete").await.into_body().collect();
    let complete = within("complete response", complete).await.unwrap();
    assert_eq!(complete.to_bytes().len(), RESPONSE);
}

/// A game call that ends before its response was read: the request is complete.
#[tokio::test]
async fn http2_connection_survives_abandoned_responses() {
    abandon_then_call(Empty::new).await;
}

/// h2 before 0.4.16 kept the window of an abandoned response until its request had ended.
#[tokio::test]
async fn http2_connection_survives_abandoned_responses_of_open_requests() {
    abandon_then_call(|| StreamBody::new(stream::pending::<Result<Frame<Bytes>, Infallible>>()))
        .await;
}

/// RUSTSEC-2026-0258: h2 queued empty DATA frames of an unread request without any limit. The
/// listener accepts HTTP/2 with prior knowledge, so this needs no TLS and no token.
#[tokio::test]
async fn listener_ends_a_flood_of_empty_data_frames() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (started, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let unread = |body: axum::body::Body| async move {
        let _body = body;
        started.send(()).unwrap();
        std::future::pending::<()>().await
    };
    let router = axum::Router::new().route("/", axum::routing::post(unread));
    let server = sirius_api_proxy::server::serve(listener, router, None, std::future::pending());
    let server = tokio::spawn(server);

    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    socket
        .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
        .await
        .unwrap();
    // Empty SETTINGS, then HEADERS that open stream 1: POST, http, "/", :authority "x".
    let settings = [0, 0, 0, 4, 0, 0, 0, 0, 0];
    let headers = [0, 0, 6, 1, 4, 0, 0, 0, 1, 0x83, 0x86, 0x84, 0x41, 1, b'x'];
    socket.write_all(&settings).await.unwrap();
    socket.write_all(&headers).await.unwrap();
    within("request accepted", requests.recv()).await.unwrap();

    // The connection may already be closed while the flood is written.
    let empty_data = [0, 0, 0, 0, 0, 0, 0, 0, 1];
    let _ = socket.write_all(&empty_data.repeat(1_000)).await;
    within("connection closed by the listener", async {
        let mut buffer = [0; 1024];
        while socket.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    })
    .await;
    server.abort();
}

/// RUSTSEC-2026-0650: nested `RawValue` markers bypassed the depth limit of serde_json and could
/// overflow the stack, which ends the process. sqlx enables the `raw_value` feature this needs.
#[test]
fn nested_raw_values_are_an_error_and_not_a_stack_overflow() {
    fn nested(layers: usize) -> Vec<u8> {
        let mut value = "1".to_owned();
        for _ in 0..layers {
            let text = format!("{}{value}{}", "[".repeat(120), "]".repeat(120))
                .replace('\\', "\\u005c")
                .replace('"', "\\u0022");
            value = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
        }
        value.into_bytes()
    }
    for layers in [300, 400] {
        let body = nested(layers);
        // The stack size of a tokio worker thread.
        let rejected = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || serde_json::from_slice::<serde_json::Value>(&body).is_err())
            .unwrap()
            .join()
            .unwrap();
        assert!(rejected, "{layers} layers must be rejected");
    }
}

/// The built-in trust store checks the game API, an HTTPS upstream proxy, PostgreSQL and
/// `rediss://`. A release can drop roots, which makes an endpoint unreachable, and only the lock
/// file decides which release is used: no manifest of this project names the crate.
#[test]
fn trust_store_changes_only_on_purpose() {
    let lock: Vec<_> = include_str!("../Cargo.lock").lines().collect();
    let versions: Vec<_> = lock
        .windows(2)
        .filter(|lines| lines[0] == r#"name = "webpki-roots""#)
        .map(|lines| lines[1])
        .collect();
    assert_eq!(
        versions,
        [r#"version = "1.0.11""#],
        "compare the roots of both releases, check who issued the certificates of the endpoints, \
         name the dropped roots in CHANGELOG.md, then change this test"
    );
}
