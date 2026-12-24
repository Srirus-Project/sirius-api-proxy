//! What a connection does when the service is asked to stop. Requests that have begun are answered
//! without a limit; everything else is bounded by the limits of a silent client.

use super::{begin_http2, body, connect, seconds, HTTP1, HTTP2, HTTPS2, LARGE, WAYS};
use http_body_util::BodyExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::sleep,
};

#[tokio::test(start_paused = true)]
async fn connections_without_a_request_end_at_once() {
    // In the middle of a handshake, and before the first byte.
    for tls in [true, false] {
        let (_client, served) = connect(tls);
        sleep(seconds(5)).await;
        served.stop.send_replace(true);
        assert_eq!(served.ended().await, 5);
    }
    for way in WAYS {
        let (mut client, served) = way.client().await;
        assert_eq!(body(client.get("/").await.unwrap()).await, "ok");
        sleep(seconds(5)).await;
        served.stop.send_replace(true);
        assert_eq!(served.ended().await, 5, "{way:?}");
        assert!(client.get("/").await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_has_begun_is_answered() {
    for way in WAYS {
        let (mut client, served) = way.client().await;
        let request = tokio::spawn(async move { body(client.get("/long").await.unwrap()).await });
        // The handler is at work, and later the answer is on its way.
        sleep(seconds(5)).await;
        served.stop.send_replace(true);
        assert_eq!(request.await.unwrap(), "abcd", "{way:?}");
        assert_eq!(served.ended().await, 1_000, "{way:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn half_sent_headers_delay_the_stop_only_until_their_limit() {
    let (mut client, served) = connect(false);
    client.write_all(b"GET / HTTP/1.1\r\nhost: ").await.unwrap();
    sleep(seconds(5)).await;
    served.stop.send_replace(true);
    assert_eq!(served.ended().await, 180);

    // The rest can still come: the request had begun.
    let (mut client, served) = connect(false);
    client.write_all(b"GET / HTTP/1.1\r\nhost: ").await.unwrap();
    sleep(seconds(5)).await;
    served.stop.send_replace(true);
    sleep(seconds(5)).await;
    client.write_all(b"localhost\r\n\r\n").await.unwrap();
    let mut answer = String::new();
    client.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    assert!(answer.contains("connection: close"), "{answer}");
    assert_eq!(served.ended().await, 10);
}

/// There is no limit for sending an answer, and a stop does not bring one.
#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_delays_the_stop_until_it_goes_on_or_leaves() {
    for way in [HTTP1, HTTP2] {
        for leaves in [false, true] {
            let (mut client, served) = way.client().await;
            let mut response = client.get("/large").await.unwrap();
            let first = response.frame().await.unwrap().unwrap().into_data();
            served.stop.send_replace(true);
            sleep(seconds(3_000)).await;
            assert!(!served.task.is_finished(), "{way:?}");
            if leaves {
                drop((response, client));
            } else {
                let rest = body(response).await;
                assert_eq!(first.unwrap().len() + rest.len(), LARGE, "{way:?}");
            }
            assert_eq!(served.ended().await, 3_000, "{way:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_http2_client_that_does_not_answer_ping_delays_the_stop_until_its_limit() {
    for way in [HTTP2, HTTPS2] {
        for request in [false, true] {
            let (mut client, served) = way.connect().await;
            begin_http2(&mut client, request).await;
            let taken = tokio::spawn(async move {
                let _ = client.read_to_end(&mut Vec::new()).await;
            });
            sleep(seconds(5)).await;
            served.stop.send_replace(true);
            let ended = served.ended().await;
            assert_eq!(ended, 180, "{way:?}, request: {request}");
            taken.await.unwrap();
        }
    }
}
