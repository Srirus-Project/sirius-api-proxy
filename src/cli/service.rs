//! What both services do once their parts are built: take the port, start the workers, answer until
//! somebody asks them to stop, and wait for the workers.
use super::Outcome;
use axum::Router;
use sirius_http::listener::{serve, LoadedTls};
use std::{
    future::{ready, Future},
    net::SocketAddr,
    pin::pin,
};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};

pub(crate) struct Service {
    /// For the log.
    pub name: &'static str,
    pub listen: SocketAddr,
    pub router: Router,
    pub tls: Option<LoadedTls>,
}
impl Service {
    /// `start` runs the workers and returns them in the order in which they are waited for. Each has
    /// to end when the value that it receives becomes true. `stop` is the request to do so; when it has
    /// ended already, nothing starts.
    pub(crate) async fn run(
        self,
        start: impl FnOnce(watch::Receiver<bool>) -> Vec<JoinHandle<()>>,
        stop: impl Future<Output = ()> + Send,
    ) -> Outcome {
        let mut stop = pin!(stop);
        // The request may have come while the parts were built. Then nothing has begun yet.
        let stopped = tokio::select! {
            biased;
            () = &mut stop => true,
            () = ready(()) => false,
        };
        if stopped {
            return Ok(());
        }
        // Without the port no worker may run: another process may be at work with the same state.
        let listener = TcpListener::bind(self.listen).await;
        let listener = listener.map_err(|error| format!("cannot use {}: {error}", self.listen))?;
        let (shutdown, stopping) = watch::channel(false);
        let workers = start(stopping);
        tracing::info!(listen = %self.listen, "{} listening", self.name);
        serve(listener, self.router, self.tls, async {
            stop.await;
            let _ = shutdown.send(true);
        })
        .await;
        for worker in workers {
            worker.await?;
        }
        Ok(())
    }
}
