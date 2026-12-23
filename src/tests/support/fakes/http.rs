//! Local HTTP servers, requests and answers.

use http_body_util::BodyExt;
use hyper::Request;
use serde_json::Value;
use tower::ServiceExt;

pub(crate) async fn body(response: axum::response::Response) -> Value {
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

pub(crate) async fn peer_send(
    app: axum::Router,
    token: &str,
    payload: Value,
) -> axum::response::Response {
    app.oneshot(
        Request::builder()
            .method("POST")
            .uri("/internal/v1/peer/query")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&payload).unwrap(),
            ))
            .unwrap(),
    )
    .await
    .unwrap()
}

pub(crate) async fn peer_http_server(app: axum::Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

/// GET with an optional If-None-Match; answers (status, headers, body bytes).
pub(crate) async fn conditional_get(
    app: &axum::Router,
    path: &str,
    token: &str,
    if_none_match: Option<&str>,
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
    if let Some(value) = if_none_match {
        request = request.header("if-none-match", value);
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

pub(crate) fn unpack_master_bundle(bytes: &[u8]) -> std::collections::BTreeMap<String, Vec<u8>> {
    use std::io::Read;
    let mut archive = tar::Archive::new(bytes);
    let mut files = std::collections::BTreeMap::new();
    for entry in archive.entries().unwrap() {
        let mut entry = entry.unwrap();
        assert!(entry.header().entry_type().is_file());
        assert_eq!(entry.header().mode().unwrap(), 0o644);
        assert_eq!(entry.header().mtime().unwrap(), 0);
        let path = entry.path().unwrap().to_str().unwrap().to_owned();
        let mut body = Vec::new();
        entry.read_to_end(&mut body).unwrap();
        assert!(files.insert(path, body).is_none());
    }
    files
}

pub(crate) fn table_admission_get(
    path: &str,
    token: &str,
    etag: Option<&str>,
) -> Request<axum::body::Body> {
    let mut request = Request::get(path).header("authorization", format!("Bearer {token}"));
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    request.body(axum::body::Body::empty()).unwrap()
}

pub(crate) async fn get_json(app: &axum::Router, path: &str, token: &str) -> (u16, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::get(path)
                .header("authorization", format!("Bearer {token}"))
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Sends `method path` with `headers`; answers (status, headers, raw body bytes).
pub(crate) async fn negotiated(
    app: &axum::Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

/// The representation bytes: decodes gzip/zstd, identity otherwise.
pub(crate) fn decoded(headers: &axum::http::HeaderMap, bytes: &[u8]) -> Vec<u8> {
    use std::io::Read;
    match headers.get("content-encoding").map(|v| v.to_str().unwrap()) {
        None => bytes.to_vec(),
        Some("gzip") => {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(bytes)
                .read_to_end(&mut out)
                .unwrap();
            out
        }
        Some("zstd") => zstd::decode_all(bytes).unwrap(),
        Some(other) => panic!("unexpected content-encoding {other}"),
    }
}

pub(crate) fn varies_on_encoding(headers: &axum::http::HeaderMap) -> bool {
    let vary = headers.get_all("vary").iter().collect::<Vec<_>>();
    assert!(vary.len() <= 1, "duplicate Vary: {vary:?}");
    vary.first()
        .is_some_and(|v| v.to_str().unwrap().eq_ignore_ascii_case("accept-encoding"))
}
