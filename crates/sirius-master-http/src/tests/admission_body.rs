//! Permits of the table read gate behind a real connection.

use crate::admission_body::attach;
use sirius_master::admission::Gate;
use std::time::Duration;

/// Through hyper, a 200 keeps its permit while a client that does not read leaves the body
/// unsent. `oneshot` never polls the body, so it cannot see hyper drop a body at its end.
#[tokio::test]
async fn master_table_admission_holds_permit_until_the_connection_takes_the_body() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Larger than loopback socket buffers and hyper's write buffer together.
    const SIZE: usize = 32 * 1024 * 1024;
    let gate = Gate::new(1, Duration::from_millis(50));
    let admitted = gate.clone();
    let app = axum::Router::new().route(
        "/",
        axum::routing::get(move || {
            let gate = admitted.clone();
            async move {
                let admission = gate.admit().await.unwrap();
                let body = axum::body::Body::from(vec![b'x'; SIZE]);
                attach(admission, axum::response::Response::new(body))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(64 * 1024).unwrap();
    let mut stream = socket.connect(address).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut status = [0u8; 12];
    stream.read_exact(&mut status).await.unwrap();
    assert_eq!(&status, b"HTTP/1.1 200");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        gate.available(),
        0,
        "released while the body was still queued"
    );
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).await.unwrap();
    let head_end = rest.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let head = String::from_utf8_lossy(&rest[..head_end]).to_ascii_lowercase();
    assert!(
        head.contains(&format!("content-length: {SIZE}\r\n")),
        "{head}"
    );
    assert_eq!(rest.len() - head_end, SIZE);
    assert!(rest[head_end..].iter().all(|b| *b == b'x'));
    tokio::time::timeout(Duration::from_secs(2), async {
        while gate.available() != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    server.abort();
}
