//! The client against wrong, late and broken answers.

use super::{
    client::{Client, Error, Policy, PRE_DISPATCH_STATUSES},
    Identity, Operation, Outcome, Request,
};
use crate::observation::Observation;
use axum::http::HeaderMap;
use bytes::Bytes;
use futures::stream::{self, StreamExt};
use serde_json::{json, Value};
use sirius_core::region::{Platform, Region};
use sirius_testkit::{http::peer_http_server, tls::untrusted_tls_fixture};
use std::{
    convert::Infallible,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

fn request() -> Request {
    Request {
        request_id: uuid::Uuid::new_v4().to_string(),
        identity: Identity {
            contract_version: 1,
            region: Region::Jp,
            environment: "release".into(),
            platform: Platform::Ios,
            client_version: "1.0.3".into(),
            protocol_sha256: "a".repeat(64),
        },
        operation: Operation::Version {},
    }
}

#[test]
fn peer_transport_pre_dispatch_statuses_are_exactly_the_executor_rejections() {
    for status in 100..=599 {
        assert_eq!(
            Error::Status(status).rejected_before_dispatch(),
            PRE_DISPATCH_STATUSES.contains(&status)
        );
        // The request was submitted; only the executor's answer proves non-execution.
        assert!(!Error::Status(status).definitely_not_sent());
    }
    for status in [200, 204, 307, 403, 408, 409, 429, 500, 502, 503, 504] {
        assert!(!Error::Status(status).rejected_before_dispatch());
    }
    for error in [Error::Timeout, Error::Transport, Error::Protocol] {
        assert!(!error.rejected_before_dispatch());
    }
}

#[test]
fn peer_transport_configuration_rejects_unscoped_credentials_and_bounds() {
    for origin in [
        "http://example.invalid",
        "https://user:SECRET@example.invalid",
        "https://example.invalid/path",
        "https://example.invalid?q=SECRET",
        "https://example.invalid/#fragment",
        "https://example.invalid\\other",
        " https://example.invalid",
    ] {
        assert!(Client::new(origin, "token", Region::Jp, false, false, Policy::default()).is_err());
    }
    for token in ["", "with space", "bad\r\nvalue"] {
        assert!(Client::new(
            "https://example.invalid",
            token,
            Region::Jp,
            false,
            false,
            Policy::default()
        )
        .is_err());
    }
    assert!(Client::new(
        "https://example.invalid",
        "token",
        Region::Cn,
        false,
        false,
        Policy::default()
    )
    .is_err());
    assert!(Policy {
        max_response_bytes: usize::MAX,
        ..Default::default()
    }
    .validate()
    .is_err());
    assert!(Policy {
        connect_timeout_ms: 20_001,
        ..Default::default()
    }
    .validate()
    .is_err());
}

#[tokio::test]
async fn peer_transport_rejects_unbound_malformed_and_oversized_replies_without_retry() {
    for case in 0..11 {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        let app = axum::Router::new().route("/internal/v1/peer/query", axum::routing::post(move |headers: HeaderMap, axum::Json(request): axum::Json<Value>| {
            let counter = counter.clone(); async move {
                counter.fetch_add(1, Ordering::Relaxed);
                assert_eq!(headers["authorization"], "Bearer fixture-peer-only");
                assert_eq!(headers["content-type"], "application/json");
                assert!(!headers.contains_key("accept-encoding"));
                let mut reply = json!({"request_id":request["request_id"],"identity":request["identity"],"observation":Observation::default(),"outcome":{"status":"success","data":{"largeId":"9223372036854775807"}}});
                let mut mime = "application/json";
                match case {
                    0 => {},
                    1 => reply["request_id"] = json!(uuid::Uuid::new_v4().to_string()),
                    2 => reply["identity"]["region"] = json!("en"),
                    3 => reply["identity"]["protocol_sha256"] = json!("0".repeat(64)),
                    4 => reply["outcome"] = json!({"status":"failure","kind":{"type":"timeout","extra":"SECRET"}}),
                    5 => reply["outcome"] = json!({"status":"failure","kind":{"type":"game","grpc_status":0}}),
                    6 => reply["outcome"]["data"] = Value::Null,
                    7 => reply["unknown"] = json!("SECRET"),
                    8 => mime = "text/html",
                    9 | 10 => reply["outcome"]["data"]["padding"] = json!("X".repeat(2048)),
                    _ => unreachable!(),
                }
                let bytes = serde_json::to_vec(&reply).unwrap();
                let body = if case == 10 {
                    axum::body::Body::from_stream(stream::iter(bytes.chunks(512).map(|b| Ok::<_, Infallible>(Bytes::copy_from_slice(b))).collect::<Vec<_>>()))
                } else { axum::body::Body::from(bytes) };
                axum::response::Response::builder().header("content-type", mime).body(body).unwrap()
            }
        }));
        let (url, server) = peer_http_server(app).await;
        let policy = Policy {
            max_response_bytes: 1024,
            ..Default::default()
        };
        let transport =
            Client::new(&url, "fixture-peer-only", Region::Jp, false, true, policy).unwrap();
        let result = transport
            .call(
                &request(),
                tokio::time::Instant::now() + Duration::from_secs(10),
            )
            .await;
        if case == 0 {
            assert!(
                matches!(result.unwrap().outcome, Outcome::Success { data } if data["largeId"] == "9223372036854775807")
            );
        } else {
            assert!(matches!(result, Err(Error::Protocol)), "case {case}");
        }
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
}

#[tokio::test]
async fn peer_transport_redirect_deadline_and_connection_failures_are_distinct() {
    let destination = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!("http://{}/leak", destination.local_addr().unwrap());
    let (url, server) = peer_http_server(axum::Router::new().route(
        "/internal/v1/peer/query",
        axum::routing::post(move || {
            let redirect = redirect.clone();
            async move {
                axum::response::Response::builder()
                    .status(307)
                    .header("location", redirect)
                    .body(axum::body::Body::empty())
                    .unwrap()
            }
        }),
    ))
    .await;
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    let request = request();
    assert!(matches!(
        transport
            .call(
                &request,
                tokio::time::Instant::now() + Duration::from_secs(10)
            )
            .await,
        Err(Error::Status(307))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(30), destination.accept())
            .await
            .is_err()
    );
    server.abort();
    for (stalled_body, request_ms, deadline_ms) in [
        (false, 500, 10_000),
        (true, 500, 10_000),
        (false, 10_000, 500),
        (true, 10_000, 500),
    ] {
        let seen = Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        let app = axum::Router::new().route(
            "/internal/v1/peer/query",
            axum::routing::post(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::Relaxed);
                    if !stalled_body {
                        tokio::time::sleep(Duration::from_secs(10)).await;
                    }
                    let chunks =
                        stream::once(async { Ok::<_, Infallible>(Bytes::from_static(b"{")) })
                            .chain(stream::once(async {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                Ok::<_, Infallible>(Bytes::from_static(b"}"))
                            }));
                    axum::response::Response::builder()
                        .header("content-type", "application/json")
                        .body(axum::body::Body::from_stream(chunks))
                        .unwrap()
                }
            }),
        );
        let (url, server) = peer_http_server(app).await;
        let policy = Policy {
            connect_timeout_ms: 500,
            request_timeout_ms: request_ms,
            ..Default::default()
        };
        let transport =
            Client::new(&url, "fixture-peer-only", Region::Jp, false, true, policy).unwrap();
        let start = tokio::time::Instant::now();
        let error = transport
            .call(&request, start + Duration::from_millis(deadline_ms))
            .await
            .err()
            .unwrap();
        assert!(matches!(error, Error::Timeout));
        assert!(!error.definitely_not_sent());
        assert!(start.elapsed() < Duration::from_secs(5));
        let error = transport
            .call(
                &request,
                tokio::time::Instant::now() - Duration::from_millis(1),
            )
            .await
            .err()
            .unwrap();
        assert!(matches!(error, Error::NotSent));
        assert!(error.definitely_not_sent());
        assert_eq!(seen.load(Ordering::Relaxed), 1);
        server.abort();
    }
    // Bound and never listening: the port refuses, and nobody else can get it meanwhile.
    let closed = tokio::net::TcpSocket::new_v4().unwrap();
    closed.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    // Windows retries a SYN answered by RST before reporting WSAECONNREFUSED, so a refused
    // loopback connection takes about two seconds there instead of failing immediately. Give
    // the call a deadline beyond that and the 5-second connect timeout, so the outcome is
    // decided by the transport's connection failure and never by the overall request deadline.
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Connect));
    assert!(error.definitely_not_sent());
}

#[tokio::test]
async fn peer_transport_tls_rejection_and_mid_body_disconnect_preserve_delivery_uncertainty() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (url, rejected) = untrusted_tls_fixture().await;
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        false,
        Policy::default(),
    )
    .unwrap();
    let request = request();
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Connect));
    assert!(tokio::time::timeout(Duration::from_secs(2), rejected)
        .await
        .unwrap()
        .unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut header = Vec::new();
        while !header.ends_with(b"\r\n\r\n") {
            header.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{").await.unwrap();
        stream.shutdown().await.unwrap();
    });
    let transport = Client::new(
        &url,
        "fixture-peer-only",
        Region::Jp,
        false,
        true,
        Policy::default(),
    )
    .unwrap();
    let error = transport
        .call(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::Transport));
    assert!(!error.definitely_not_sent());
    assert!(!error.to_string().contains("fixture-peer-only"));
    server.await.unwrap();
}
