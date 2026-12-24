//! A gRPC game server over HTTP/2 without TLS that answers from a script.

use crate::protocol::message;
use bytes::Bytes;
use futures::{stream, StreamExt};
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header::HeaderMap,
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::json;
use std::{
    collections::VecDeque,
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

pub fn framed(bytes: Vec<u8>) -> Vec<u8> {
    let mut b = vec![0];
    b.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    b.extend(bytes);
    b
}

#[derive(Clone)]
pub struct Reply {
    pub bytes: Vec<u8>,
    pub headers: HeaderMap,
    pub trailers: HeaderMap,
    pub http_status: u16,
    pub delay: Duration,
    pub gate: Option<Arc<tokio::sync::Semaphore>>,
    /// Whether the body goes on without another byte after `bytes`, so that no trailers follow.
    pub endless: bool,
}

impl Reply {
    pub fn version() -> Self {
        Self {
            bytes: framed(message(
                "app.masterdata.VersionResponse",
                json!({"version":"master-fixture"}),
            )),
            headers: HeaderMap::new(),
            trailers: HeaderMap::from_iter([(
                "grpc-status".parse().unwrap(),
                "0".parse().unwrap(),
            )]),
            http_status: 200,
            delay: Duration::ZERO,
            gate: None,
            endless: false,
        }
    }
    pub fn header(mut self, key: &'static str, value: &str) -> Self {
        self.headers.insert(key, value.parse().unwrap());
        self
    }
}

/// Path, headers and body of each request.
pub type ReceivedRequests = Arc<Mutex<Vec<(String, HeaderMap, Vec<u8>)>>>;

/// A running server with what it received. It ends with this value.
pub struct Fixture {
    pub url: String,
    pub received: ReceivedRequests,
    pub task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answers the requests with `replies`, in order. One more request is a failure.
pub async fn fixture(replies: Vec<Reply>) -> Fixture {
    let replies = Mutex::new(VecDeque::from(replies));
    serve(move |_| replies.lock().unwrap().pop_front().expect("unexpected RPC")).await
}

/// Answers every request with what `answer` returns for its path. A request gets its answer before
/// its body is read, so parallel requests are answered in the order of their arrival.
pub(crate) async fn serve(answer: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Fixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let seen = received.clone();
    let answer = Arc::new(answer);
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            let answer = answer.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let seen = seen.clone();
                    let reply = answer(request.uri().path());
                    async move {
                        let (parts, body) = request.into_parts();
                        let body = body.collect().await.unwrap().to_bytes();
                        seen.lock().unwrap().push((
                            parts.uri.path().into(),
                            parts.headers,
                            body.to_vec(),
                        ));
                        if let Some(gate) = &reply.gate {
                            gate.acquire().await.unwrap().forget();
                        }
                        tokio::time::sleep(reply.delay).await;
                        // Split the unary message across HTTP DATA frames; gRPC framing is independent.
                        let split = reply.bytes.len().min(3);
                        let data = [&reply.bytes[..split], &reply.bytes[split..]];
                        let data = data.map(|part| Frame::data(Bytes::copy_from_slice(part)));
                        let (endless, trailers) = (reply.endless, reply.trailers);
                        let trailers = stream::once(async move {
                            if endless {
                                std::future::pending::<()>().await;
                            }
                            Frame::trailers(trailers)
                        });
                        let frames = stream::iter(data).chain(trailers);
                        let mut response = Response::builder()
                            .status(reply.http_status)
                            .header("content-type", "application/grpc+proto")
                            .body(StreamBody::new(frames.map(Ok::<_, Infallible>)))
                            .unwrap();
                        response.headers_mut().extend(reply.headers);
                        Ok::<_, Infallible>(response)
                    }
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(socket), service)
                    .await;
            });
        }
    });
    Fixture {
        url,
        received,
        task,
    }
}

pub async fn wait_for_requests(f: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.received.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

pub fn paths(f: &Fixture) -> Vec<String> {
    f.received
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.0.clone())
        .collect()
}

pub fn count(f: &Fixture, path: &str) -> usize {
    paths(f).iter().filter(|p| *p == path).count()
}

/// (route, x-master-version) of every request the fixture received.
pub fn sent_versions(f: &Fixture) -> Vec<(String, Option<String>)> {
    f.received
        .lock()
        .unwrap()
        .iter()
        .map(|(route, headers, _)| {
            (
                route.clone(),
                headers
                    .get("x-master-version")
                    .map(|v| v.to_str().unwrap().to_owned()),
            )
        })
        .collect()
}

pub fn sent(route: &str, version: Option<&str>) -> (String, Option<String>) {
    (route.to_owned(), version.map(str::to_owned))
}
