//! `docker stop` as a service sees it. A binary of its own, because a signal reaches the whole process.
#![cfg(unix)]

use sirius_http::{listener::serve, shutdown::shutdown_signal};
use std::time::Duration;
use tokio::{net::TcpStream, process::Command, time::timeout};

const LIMIT: Duration = Duration::from_secs(30);

/// Sends a signal to this process. It has arrived when the function returns.
async fn send(name: &str) {
    let send = format!("kill -s {name} {}", std::process::id());
    let status = Command::new("sh").args(["-c", &send]).status();
    assert!(timeout(LIMIT, status).await.unwrap().unwrap().success());
}

/// The first signal comes before anybody waits for it, as during a slow start. Without a handler it
/// would end this process, and a handler that the first poll installs would never hear of it.
#[tokio::test]
async fn a_signal_stops_the_service_even_before_somebody_waits_for_it() {
    for name in ["TERM", "INT"] {
        let stop = shutdown_signal();
        send(name).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let served = serve(listener, axum::Router::new(), None, stop);
        timeout(LIMIT, served).await.expect(name);
        assert!(TcpStream::connect(address).await.is_err());
    }

    // One that comes while the service runs, with a connection that has no request.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let served = serve(listener, axum::Router::new(), None, shutdown_signal());
    let client = async {
        let client = TcpStream::connect(address).await.unwrap();
        send("TERM").await;
        client
    };
    let (_client, ()) = timeout(LIMIT, async { tokio::join!(client, served) })
        .await
        .unwrap();
}
