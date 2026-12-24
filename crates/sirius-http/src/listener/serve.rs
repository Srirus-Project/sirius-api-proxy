//! Serves the routes of a service until it is asked to stop.
use super::{accept::next_client, connection::Connections, LoadedTls};
use axum::Router;
use std::{future::Future, pin::pin, sync::Arc};
use tokio::{net::TcpListener, sync::watch};

/// Answers clients until `shutdown` ends. Then the port is closed at once, and the function returns
/// when every request that has begun is answered, however long that takes.
///
/// The caller validates/loads TLS before binding and before starting background work.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    tls: Option<LoadedTls>,
    shutdown: impl Future<Output = ()> + Send,
) {
    let connections = Arc::new(Connections::new(router, tls));
    // Every open connection has a receiver: it learns from it that the service stops, and the sender
    // knows from it who is left.
    let (stopping, stop) = watch::channel(false);
    let mut shutdown = pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            client = next_client(&listener) => client,
            () = &mut shutdown => break,
        };
        let (connections, stop) = (connections.clone(), stop.clone());
        tokio::spawn(async move { connections.serve(stream, peer, stop).await });
    }
    drop((listener, stop));
    stopping.send_replace(true);
    stopping.closed().await;
}
