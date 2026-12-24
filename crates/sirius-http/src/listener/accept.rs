//! Takes the clients from the port. Descriptors run out when clients vanish and nobody notices, and
//! once they have, no client gets in: so every connection asks for signs of life, and a port that
//! cannot be served is reported.
use socket2::{SockRef, TcpKeepalive};
use std::{future::Future, io, net::SocketAddr, time::Duration};
use tokio::net::{TcpListener, TcpStream};

/// The system probes a client that was silent for a minute and gives it up when it does not react to
/// six probes in another one. It never does so while data is on its way: then its retransmission
/// limit decides.
const KEEPALIVE: TcpKeepalive = TcpKeepalive::new()
    .with_time(Duration::from_secs(60))
    .with_interval(Duration::from_secs(10))
    .with_retries(6);
const RETRY: Duration = Duration::from_secs(1);

/// The next connection of `listener`. Dropping the future loses none.
pub(super) async fn next_client(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    let (stream, peer) = without_failures(|| listener.accept()).await;
    // Some systems refuse this for a client that is gone already. Reading from it says so as well.
    if SockRef::from(&stream)
        .set_tcp_keepalive(&KEEPALIVE)
        .is_err()
    {
        tracing::debug!(
            error_code = "tcp_keepalive_unavailable",
            "a connection has no TCP keepalive"
        );
    }
    (stream, peer)
}

/// The first success of `accept`. A failure of the system, in practice a process without free
/// descriptors, can last: it is tried again every second and logged when it begins and when it ends.
pub(super) async fn without_failures<T, F>(mut accept: impl FnMut() -> F) -> T
where
    F: Future<Output = io::Result<T>>,
{
    let mut failing = false;
    loop {
        match accept().await {
            Ok(connection) => {
                if failing {
                    tracing::info!(
                        event = "listener_accept_recovered",
                        "the listener accepts connections again"
                    );
                }
                return connection;
            }
            Err(error) if client_gave_up(&error) => {}
            Err(error) => {
                if !failing {
                    tracing::error!(
                        event = "listener_accept_failed",
                        error_code = reason(&error),
                        "the listener cannot accept connections and tries again every second"
                    );
                }
                failing = true;
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

/// EMFILE and ENFILE have no kind of their own; WSAEMFILE is their number on Windows.
fn reason(error: &io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(23 | 24 | 10_024) => "too_many_open_files",
        _ => "accept_failed",
    }
}

/// The client left before its connection was taken. The port itself is in order.
fn client_gave_up(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
    )
}
