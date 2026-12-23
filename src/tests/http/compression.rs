//! Response compression of the bare layer.

use crate::tests::support::{compression_on, decoded, negotiated, varies_on_encoding};
use bytes::Bytes;
use serde_json::{json, Value};

/// A JSON string document of exactly `len` bytes.
fn compression_json(len: usize) -> Vec<u8> {
    let mut bytes = vec![b'"'];
    bytes.extend((0..len - 2).map(|i| b"sirius-master-row-"[i % 18]));
    bytes.push(b'"');
    bytes
}

fn canned(
    status: u16,
    headers: &[(&'static str, &'static str)],
    body: Vec<u8>,
) -> axum::routing::MethodRouter {
    let headers = headers.to_vec();
    let body = Bytes::from(body);
    axum::routing::get(move || {
        let (headers, body) = (headers.clone(), body.clone());
        async move {
            let mut response = axum::http::Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            response.body(axum::body::Body::from(body)).unwrap()
        }
    })
}

const COMPRESSION_PATHS: [&str; 8] = [
    "/json",
    "/small",
    "/threshold",
    "/missing",
    "/unavailable",
    "/tar",
    "/encoded",
    "/not-modified",
];

fn compression_test_router() -> axum::Router {
    const JSON: (&str, &str) = ("content-type", "application/json");
    axum::Router::new()
        .route(
            "/json",
            canned(
                200,
                &[
                    JSON,
                    ("etag", "\"fixture-etag\""),
                    ("content-length", "65536"),
                    ("x-master-version", "fixture-v1"),
                ],
                compression_json(65536),
            ),
        )
        .route("/small", canned(200, &[JSON], compression_json(1023)))
        .route("/threshold", canned(200, &[JSON], compression_json(1024)))
        .route("/missing", canned(404, &[JSON], compression_json(2048)))
        .route("/unavailable", canned(503, &[JSON], compression_json(2048)))
        .route(
            "/tar",
            canned(
                200,
                &[
                    ("content-type", "application/x-tar"),
                    ("content-length", "2048"),
                ],
                vec![0; 2048],
            ),
        )
        .route(
            "/encoded",
            canned(
                200,
                &[JSON, ("content-encoding", "gzip")],
                compression_json(2048),
            ),
        )
        .route(
            "/not-modified",
            canned(304, &[JSON, ("etag", "\"fixture-etag\"")], Vec::new()),
        )
}

#[tokio::test]
async fn http_compression_layer_negotiates_gzip_zstd_and_identity() {
    let app = crate::http_compression::wrap(compression_test_router(), compression_on().as_ref());
    let original = compression_json(65536);
    for (accept, expected) in [
        (None, None),
        (Some("gzip"), Some("gzip")),
        (Some("zstd"), Some("zstd")),
        (Some("gzip, zstd"), Some("zstd")),
        (Some("gzip;q=1, zstd;q=0.5"), Some("gzip")),
        (Some("br"), None),
        (Some("*"), None),
        (Some("gzip;q=0"), None),
        (Some("identity"), None),
    ] {
        let headers = accept
            .map(|a| vec![("accept-encoding", a)])
            .unwrap_or_default();
        let (status, headers, bytes) = negotiated(&app, "GET", "/json", &headers).await;
        assert_eq!(status, 200);
        assert_eq!(
            headers.get("content-encoding").map(|v| v.to_str().unwrap()),
            expected,
            "{accept:?}"
        );
        assert_eq!(decoded(&headers, &bytes), original, "{accept:?}");
        assert!(varies_on_encoding(&headers), "{accept:?}");
        assert_eq!(headers["x-master-version"], "fixture-v1");
        assert_eq!(headers["content-type"], "application/json");
        if expected.is_some() {
            assert!(headers.get("content-length").is_none());
            assert_eq!(headers["etag"], "W/\"fixture-etag\"");
            assert!(bytes.len() < original.len() / 4);
        } else {
            assert_eq!(bytes, original);
            assert_eq!(headers["content-length"], "65536");
            assert_eq!(headers["etag"], "\"fixture-etag\"");
        }
    }
    // The threshold is inclusive.
    let (_, headers, bytes) =
        negotiated(&app, "GET", "/threshold", &[("accept-encoding", "gzip")]).await;
    assert_eq!(headers["content-encoding"], "gzip");
    assert_eq!(decoded(&headers, &bytes), compression_json(1024));
}

#[tokio::test]
async fn http_compression_skips_small_errors_non_json_and_conditional() {
    let app = crate::http_compression::wrap(compression_test_router(), compression_on().as_ref());
    let gzip = [("accept-encoding", "gzip, zstd")];
    let (status, headers, bytes) = negotiated(&app, "GET", "/small", &gzip).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(bytes, compression_json(1023));
    assert!(varies_on_encoding(&headers));
    for (path, code) in [("/missing", 404), ("/unavailable", 503)] {
        let (status, headers, bytes) = negotiated(&app, "GET", path, &gzip).await;
        assert_eq!(status, code);
        assert!(headers.get("content-encoding").is_none(), "{path}");
        assert!(headers.get("vary").is_none(), "{path}");
        assert_eq!(bytes, compression_json(2048));
    }
    // Bundles keep their exact length and are never negotiated.
    let (status, headers, bytes) = negotiated(&app, "GET", "/tar", &gzip).await;
    assert_eq!(status, 200);
    assert!(headers.get("content-encoding").is_none());
    assert!(headers.get("vary").is_none());
    assert_eq!(headers["content-length"], "2048");
    assert_eq!(bytes, vec![0; 2048]);
    // Already-encoded bodies are passed through untouched.
    let (status, headers, bytes) = negotiated(&app, "GET", "/encoded", &gzip).await;
    assert_eq!(status, 200);
    assert_eq!(
        headers
            .get_all("content-encoding")
            .iter()
            .collect::<Vec<_>>(),
        ["gzip"]
    );
    assert_eq!(bytes, compression_json(2048));
    // 304: empty, identity, strong validator, still varies.
    let (status, headers, bytes) = negotiated(&app, "GET", "/not-modified", &gzip).await;
    assert_eq!(status, 304);
    assert!(bytes.is_empty());
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["etag"], "\"fixture-etag\"");
    assert!(varies_on_encoding(&headers));
    // HEAD is answered normally, without a body.
    let (status, _, bytes) = negotiated(&app, "HEAD", "/json", &gzip).await;
    assert_eq!(status, 200);
    assert!(bytes.is_empty());
}

#[tokio::test]
async fn http_compression_disabled_is_byte_identical() {
    let plain = compression_test_router();
    let off = crate::http_compression::Config { enabled: false };
    for app in [
        crate::http_compression::wrap(compression_test_router(), None),
        crate::http_compression::wrap(compression_test_router(), Some(&off)),
    ] {
        for path in COMPRESSION_PATHS {
            for accept in [vec![], vec![("accept-encoding", "gzip, zstd")]] {
                let expected = negotiated(&plain, "GET", path, &accept).await;
                let actual = negotiated(&app, "GET", path, &accept).await;
                assert!(actual.1.get("vary").is_none(), "{path}");
                assert_eq!(actual, expected, "{path}");
            }
        }
    }
}

#[tokio::test]
async fn json_client_errors_drops_content_encoding() {
    let app = crate::error::json_client_errors(axum::Router::new().route(
        "/encoded",
        canned(
            404,
            &[("content-type", "text/plain"), ("content-encoding", "gzip")],
            b"not json".to_vec(),
        ),
    ));
    let (status, headers, bytes) = negotiated(&app, "GET", "/encoded", &[]).await;
    assert_eq!(status, 404);
    assert!(headers.get("content-encoding").is_none());
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"error":"not found","code":"not_found"})
    );
}
