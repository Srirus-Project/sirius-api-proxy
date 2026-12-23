//! A local HTTP server that accepts every request, keeps it and gives one fixed answer.

use crate::tests::support::peer_http_server;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use serde_json::{Map, Value};
use std::sync::{Arc, Mutex};

pub(super) struct Recorder {
    pub(super) origin: String,
    received: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::JoinHandle<()>,
}
impl Recorder {
    pub(super) async fn start(status: u16, answer: impl Into<String>) -> Self {
        let status = StatusCode::from_u16(status).unwrap();
        let answer = answer.into();
        let received = Arc::new(Mutex::new(Vec::new()));
        let seen = received.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
                let (seen, answer) = (seen.clone(), answer.clone());
                async move {
                    seen.lock()
                        .unwrap()
                        .push(request(&method, &uri, &headers, body));
                    (status, answer)
                }
            },
        );
        let (origin, server) = peer_http_server(app).await;
        Self {
            origin,
            received,
            server,
        }
    }
    /// Every request so far, without the headers that name this server.
    pub(super) fn received(&self) -> Value {
        self.received.lock().unwrap().clone().into()
    }
}
impl Drop for Recorder {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn request(method: &Method, uri: &Uri, headers: &HeaderMap, body: String) -> Value {
    let headers: Map<_, _> = headers
        .iter()
        .filter(|(name, _)| *name != "host")
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().into()))
        .collect();
    serde_json::json!({"request": format!("{method} {uri}"), "headers": headers, "body": body})
}
