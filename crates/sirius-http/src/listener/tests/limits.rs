//! What ends a connection while the service runs, and what does not.

use super::{
    begin_http2, body, connect, connect_to, seconds, Client, HTTP1, HTTP2, HTTPS1, HTTPS2, LARGE,
    PREFACE, WAYS,
};
use axum::{body::Body, routing::get, Router};
use futures::stream;
use http_body_util::BodyExt;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot::error::TryRecvError,
    time::{sleep, Instant},
};

#[tokio::test(start_paused = true)]
async fn a_client_that_says_nothing_is_closed_after_three_minutes() {
    // With TLS the client has already agreed on a protocol, and on HTTP/2 the server is waiting for
    // the first bytes of it.
    for way in [HTTP1, HTTPS1, HTTPS2] {
        let (mut client, served) = way.connect().await;
        assert_eq!(served.ended().await, 180, "{way:?}");
        assert!(client.read_u8().await.is_err());
    }
    // An unfinished handshake has its own limit, which the configuration sets.
    let (_client, served) = connect(true);
    assert_eq!(served.ended().await, 10);
}

#[tokio::test(start_paused = true)]
async fn half_sent_headers_do_not_hold_a_connection() {
    let (mut client, served) = connect(false);
    let drip = tokio::spawn(async move {
        client.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
        // One more line now and then is no request either.
        while client.write_all(b"x-line: 1\r\n").await.is_ok() {
            sleep(seconds(50)).await;
        }
    });
    assert_eq!(served.ended().await, 180);
    drip.await.unwrap();

    // The client can stop at every byte of the HTTP/2 preface.
    for length in 1..PREFACE.len() {
        let (mut client, served) = connect(false);
        client.write_all(&PREFACE[..length]).await.unwrap();
        assert!(served.ended().await <= 180, "{length}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_idle_connection_waits_three_minutes_for_the_next_request() {
    for way in [HTTP1, HTTPS1] {
        let (mut client, served) = way.client().await;
        for _ in 0..3 {
            assert_eq!(body(client.get("/").await.unwrap()).await, "ok");
            sleep(seconds(170)).await;
        }
        assert_eq!(body(client.get("/").await.unwrap()).await, "ok");
        assert_eq!(served.ended().await, 3 * 170 + 180, "{way:?}");
        assert!(client.get("/").await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_download_may_take_longer_than_every_limit() {
    for way in WAYS {
        let (mut client, _served) = way.client().await;
        let start = Instant::now();
        let response = client.get("/long").await.unwrap();
        assert_eq!(start.elapsed().as_secs(), 200, "{way:?}");
        assert_eq!(body(response).await, "abcd", "{way:?}");
        assert_eq!(start.elapsed().as_secs(), 1_000, "{way:?}");
        // And the connection is as good as before.
        assert_eq!(body(client.get("/").await.unwrap()).await, "ok");
    }
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_gets_the_rest_when_it_goes_on() {
    for way in WAYS {
        let (mut client, _served) = way.client().await;
        let mut response = client.get("/large").await.unwrap();
        let first = response.frame().await.unwrap().unwrap().into_data();
        sleep(seconds(3_000)).await;
        let rest = body(response).await;
        assert_eq!(first.unwrap().len() + rest.len(), LARGE, "{way:?}");
    }
}

/// The system of a client can be alive while nobody in it answers: a frozen process, or a proxy that
/// lost its other side.
#[tokio::test(start_paused = true)]
async fn an_http2_client_that_does_not_answer_ping_is_closed_after_three_minutes() {
    for way in [HTTP2, HTTPS2] {
        for request in [false, true] {
            let (mut client, served) = way.connect().await;
            begin_http2(&mut client, request).await;
            // It still takes what the server sends.
            let sent = tokio::spawn(async move {
                let mut sent = Vec::new();
                let _ = client.read_to_end(&mut sent).await;
                sent
            });
            let case = format!("{way:?}, request: {request}");
            assert_eq!(served.ended().await, 180, "{case}");
            // The PING was sent, and it was the reason: 8 bytes, type 6, no flags, stream 0.
            let sent = sent.await.unwrap();
            let ping = [0, 0, 8, 6, 0, 0, 0, 0, 0];
            assert!(sent.windows(9).any(|part| part == ping), "{case}");
        }
    }
}

/// When its buffers are full as well, the server cannot even tell it that the connection is over.
/// The work for it still ends in time, and the connection when the client leaves.
#[tokio::test(start_paused = true)]
async fn an_http2_client_that_neither_reads_nor_answers_ping_loses_its_request() {
    let (work, mut worker) = tokio::sync::oneshot::channel::<()>();
    let work = Arc::new(Mutex::new(Some(work)));
    let large = move || async move {
        let work = work.lock().unwrap().take();
        let parts = stream::repeat_with(move || {
            assert!(work.is_some(), "a second request");
            Ok::<_, Infallible>("x".repeat(1_000))
        });
        Body::from_stream(parts)
    };
    let (mut client, served) = connect_to(Router::new().route("/long", get(large)), None);
    begin_http2(&mut client, true).await;
    sleep(seconds(179)).await;
    assert!(worker.try_recv() == Err(TryRecvError::Empty), "too early");
    sleep(seconds(2)).await;
    assert!(worker.try_recv() == Err(TryRecvError::Closed), "too late");
    assert!(!served.task.is_finished());
    drop(client);
    assert_eq!(served.ended().await, 181);
}

#[tokio::test(start_paused = true)]
async fn an_http2_client_that_answers_ping_may_stay_idle() {
    for way in [HTTP2, HTTPS2] {
        let (mut client, served) = way.client().await;
        assert!(matches!(client, Client::Two(_)));
        sleep(seconds(3_000)).await;
        assert!(!served.task.is_finished());
        assert_eq!(body(client.get("/").await.unwrap()).await, "ok", "{way:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn every_way_reaches_the_routes_and_their_client_errors() {
    for way in WAYS {
        let (mut client, _served) = way.client().await;
        assert_eq!(body(client.get("/").await.unwrap()).await, "ok", "{way:?}");
        let missing = client.get("/missing").await.unwrap();
        assert_eq!(missing.status(), 404);
        let error = missing.into_body().collect().await.unwrap().to_bytes();
        assert!(error.starts_with(b"{"), "client errors are JSON");
    }
}
