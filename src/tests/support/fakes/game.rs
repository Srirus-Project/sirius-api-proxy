//! An h2c game server that answers from a script.

use bytes::Bytes;
use futures::stream;
use http_body_util::{BodyExt, StreamBody};
use hyper::{
    body::{Frame, Incoming},
    header::HeaderMap,
    Request, Response,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage};
use serde_json::{json, Value};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(crate) fn pool() -> DescriptorPool {
    DescriptorPool::decode(
        include_bytes!("../../../../tests/fixtures/proxy-descriptors.pb").as_slice(),
    )
    .unwrap()
}

pub(crate) fn message(name: &str, value: Value) -> Vec<u8> {
    DynamicMessage::deserialize(pool().get_message_by_name(name).unwrap(), value)
        .unwrap()
        .encode_to_vec()
}

pub(crate) fn framed(bytes: Vec<u8>) -> Vec<u8> {
    let mut b = vec![0];
    b.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    b.extend(bytes);
    b
}

#[derive(Clone)]
pub(crate) struct Reply {
    pub(crate) bytes: Vec<u8>,
    pub(crate) headers: HeaderMap,
    pub(crate) trailers: HeaderMap,
    pub(crate) http_status: u16,
    pub(crate) delay: Duration,
    pub(crate) gate: Option<Arc<tokio::sync::Semaphore>>,
}

impl Reply {
    pub(crate) fn version() -> Self {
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
        }
    }
    pub(crate) fn header(mut self, key: &'static str, value: &str) -> Self {
        self.headers.insert(key, value.parse().unwrap());
        self
    }
}

pub(crate) type ReceivedRequests = Arc<Mutex<Vec<(String, HeaderMap, Vec<u8>)>>>;

pub(crate) struct Fixture {
    pub(crate) url: String,
    pub(crate) received: ReceivedRequests,
    pub(crate) task: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) async fn fixture(replies: Vec<Reply>) -> Fixture {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let seen = received.clone();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
    let task = tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            let replies = replies.clone();
            tokio::spawn(async move {
                let service = hyper::service::service_fn(move |request: Request<Incoming>| {
                    let seen = seen.clone();
                    let reply = replies.lock().unwrap().pop_front().expect("unexpected RPC");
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
                        let frames = vec![
                            Ok::<_, Infallible>(Frame::data(Bytes::copy_from_slice(
                                &reply.bytes[..split],
                            ))),
                            Ok(Frame::data(Bytes::copy_from_slice(&reply.bytes[split..]))),
                            Ok(Frame::trailers(reply.trailers)),
                        ];
                        let mut response = Response::builder()
                            .status(reply.http_status)
                            .header("content-type", "application/grpc+proto")
                            .body(StreamBody::new(stream::iter(frames)))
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

pub(crate) async fn wait_for_requests(f: &Fixture, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.received.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

pub(crate) fn paths(f: &Fixture) -> Vec<String> {
    f.received
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.0.clone())
        .collect()
}

pub(crate) fn count(f: &Fixture, path: &str) -> usize {
    paths(f).iter().filter(|p| *p == path).count()
}

/// (route, x-master-version) of every request the fixture received.
pub(crate) fn sent_versions(f: &Fixture) -> Vec<(String, Option<String>)> {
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

pub(crate) fn sent(route: &str, version: Option<&str>) -> (String, Option<String>) {
    (route.to_owned(), version.map(str::to_owned))
}
