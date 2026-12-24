//! One connection: the TLS handshake, HTTP/1.1 or HTTP/2, and the limits for a client that is silent.
//!
//! The limits end connections that nobody uses. There is none for a whole request, for the work of a
//! handler or for sending an answer, and none may be added here: large downloads take their time.
//! They are constants because no deployment has to tune them.
use super::LoadedTls;
use axum::{extract::ConnectInfo, Extension, Router};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
    service::TowerToHyperService,
};
use std::{net::SocketAddr, pin::pin, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::watch,
};
use tower::Layer;

/// For the headers of a request, from the start of the connection or the end of the answer before.
/// This makes it the limit of an idle connection too, and of the time until a client has said which
/// protocol it speaks. Client pools and proxies commonly drop a connection after 60 to 120 idle
/// seconds. This is longer, so that they are the ones who close: a request that meets a connection
/// that the server is closing would fail.
const HEADERS: Duration = Duration::from_secs(180);
/// An HTTP/2 client that was silent for this long gets a PING. One that answers may stay idle.
const PING_AFTER: Duration = Duration::from_secs(60);
/// Without an answer to the PING the connection ends. The PING has to wait behind everything that is
/// on its way already, which can be megabytes to a slow client.
const PING_ANSWER: Duration = Duration::from_secs(120);

/// What all connections of a listener have in common.
pub(super) struct Connections {
    http: Builder<TokioExecutor>,
    router: Router,
    tls: Option<LoadedTls>,
}
impl Connections {
    pub(super) fn new(router: Router, tls: Option<LoadedTls>) -> Self {
        let mut http = Builder::new(TokioExecutor::new());
        http.http1()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADERS);
        http.http2()
            .timer(TokioTimer::new())
            .keep_alive_interval(PING_AFTER)
            .keep_alive_timeout(PING_ANSWER);
        Self {
            http,
            router: crate::error::json_client_errors(router),
            tls,
        }
    }

    /// Answers one client until either side closes the connection. When `stop` becomes true, requests
    /// that have begun are still answered and no other is taken.
    pub(super) async fn serve<S>(
        &self,
        stream: S,
        peer: SocketAddr,
        mut stop: watch::Receiver<bool>,
    ) where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let Some(tls) = &self.tls else {
            return self.answer(stream, peer, stop).await;
        };
        let secured = tokio::select! {
            secured = tls.handshake(stream) => secured,
            // Before the end of the handshake there is no request to wait for.
            () = stopped(&mut stop) => return,
        };
        // What went wrong is the business of the client: it knows, and nothing was asked yet.
        if let Ok(stream) = secured {
            self.answer(stream, peer, stop).await;
        }
    }

    async fn answer<S>(&self, stream: S, peer: SocketAddr, mut stop: watch::Receiver<bool>)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let service = Extension(ConnectInfo(peer)).layer(self.router.clone());
        let connection = self
            .http
            .serve_connection(TokioIo::new(stream), TowerToHyperService::new(service));
        let mut connection = pin!(connection);
        // The errors are those of clients that broke off or passed a limit.
        tokio::select! {
            _ = &mut connection => return,
            () = stopped(&mut stop) => connection.as_mut().graceful_shutdown(),
        }
        let _ = connection.await;
    }
}

/// Also ends when the listener is gone.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}
