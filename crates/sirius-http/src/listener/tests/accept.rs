//! How connections are taken from the port.

use super::seconds;
use crate::listener::accept::{next_client, without_failures};
use sirius_testkit::capture::Capture;
use std::{
    future::{ready, Future},
    io::{self, ErrorKind},
};
use tokio::time::Instant;
use tracing::{instrument::WithSubscriber, Dispatch};

/// What `work` returns and the lines that it logs.
async fn logged<T>(work: impl Future<Output = T>) -> (T, Vec<String>) {
    let logs = Capture::default();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).without_time();
    let subscriber: Dispatch = subscriber.with_writer(logs.clone()).finish().into();
    // Without a second dispatcher a parallel test without a subscriber could switch the callsite off.
    let _second = Dispatch::new(tracing_subscriber::registry());
    let result = work.with_subscriber(subscriber).await;
    let text = logs.text();
    let lines = text.lines().map(|line| line.trim_start().into()).collect();
    (result, lines)
}

#[tokio::test(start_paused = true)]
async fn a_failing_port_is_tried_every_second_and_logged_once() {
    // EMFILE: this process has no descriptor left.
    let exhausted = || Err(io::Error::from_raw_os_error(24));
    let mut answers = [
        exhausted(),
        exhausted(),
        exhausted(),
        Ok(1),
        Ok(2),
        Err(ErrorKind::OutOfMemory.into()),
        Ok(3),
    ]
    .into_iter();
    let start = Instant::now();
    let (_, lines) = logged(async {
        for (connection, elapsed) in [(1, 3), (2, 3), (3, 4)] {
            let next = without_failures(|| ready(answers.next().unwrap())).await;
            assert_eq!(next, connection);
            assert_eq!(start.elapsed(), seconds(elapsed));
        }
    })
    .await;
    let failed = |reason| {
        format!(
            r#"ERROR sirius_http::listener::accept: the listener cannot accept connections and tries again every second event="listener_accept_failed" error_code="{reason}""#
        )
    };
    let recovered = r#"INFO sirius_http::listener::accept: the listener accepts connections again event="listener_accept_recovered""#;
    assert_eq!(
        lines,
        [
            &failed("too_many_open_files"),
            recovered,
            &failed("accept_failed"),
            recovered,
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_client_that_gave_up_is_no_failure_of_the_port() {
    let mut answers = [
        Err(ErrorKind::ConnectionAborted.into()),
        Err(ErrorKind::ConnectionReset.into()),
        Ok(1),
    ]
    .into_iter();
    let start = Instant::now();
    let taken = without_failures(|| ready(answers.next().unwrap()));
    let (connection, lines) = logged(taken).await;
    assert_eq!((connection, start.elapsed()), (1, seconds(0)));
    assert_eq!(lines, Vec::<String>::new());
}

#[tokio::test]
async fn every_connection_asks_a_silent_client_for_signs_of_life() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = tokio::net::TcpStream::connect(address).await.unwrap();
    let (stream, peer) = next_client(&listener).await;
    assert_eq!(peer, client.local_addr().unwrap());
    let socket = socket2::SockRef::from(&stream);
    assert!(socket.keepalive().unwrap());
    // Windows does not tell all of them.
    #[cfg(unix)]
    {
        assert_eq!(socket.tcp_keepalive_time().unwrap(), seconds(60));
        assert_eq!(socket.tcp_keepalive_interval().unwrap(), seconds(10));
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), 6);
    }
}
