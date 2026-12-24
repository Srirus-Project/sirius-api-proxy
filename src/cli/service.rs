//! What both services do once their parts are built: take the port, start the workers, answer until
//! somebody asks them to stop, and wait for the workers.
use super::Outcome;
use axum::Router;
use sirius_http::listener::{serve, LoadedTls};
use std::{future::Future, net::SocketAddr};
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
    /// to end when the value that it receives becomes true.
    pub(crate) async fn run(
        self,
        start: impl FnOnce(watch::Receiver<bool>) -> Vec<JoinHandle<()>>,
        stop: impl Future<Output = ()> + Send,
    ) -> Outcome {
        // Without the port no worker may run: another process may be at work with the same state.
        let listener = TcpListener::bind(self.listen).await?;
        let (shutdown, stopping) = watch::channel(false);
        let workers = start(stopping);
        tracing::info!(listen = %self.listen, "{} listening", self.name);
        let result = serve(listener, self.router, self.tls, async {
            stop.await;
            let _ = shutdown.send(true);
        })
        .await;
        // The listener can also end by itself.
        let _ = shutdown.send(true);
        for worker in workers {
            worker.await?;
        }
        result?;
        Ok(())
    }
}

/// Ends when the environment asks the program to stop. Panics when it has no way to be asked.
pub(super) async fn stop_signal() {
    sirius_http::shutdown::signal()
        .await
        .expect("signal handler");
}
