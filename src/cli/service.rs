//! What both services do once their parts are built: take the ports, start the workers, answer until
//! somebody asks them to stop, and wait for the workers.
use super::Outcome;
use axum::Router;
use sirius_http::{
    endpoints::Endpoint,
    listener::{serve, LoadedTls},
};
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
    /// A second port with its routes.
    pub internal: Option<Endpoint>,
    /// For both ports.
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
        // Without its ports no worker may run: another process may be at work with the same state.
        let listener = bind(self.listen).await?;
        let internal = match self.internal {
            Some(endpoint) => Some((bind(endpoint.listen).await?, endpoint)),
            None => None,
        };
        let (shutdown, stopping) = watch::channel(false);
        let workers = start(stopping.clone());
        tracing::info!(listen = %self.listen, "{} listening", self.name);
        let public = serve(listener, self.router, self.tls.clone(), asked(&stopping));
        let internal = async {
            if let Some((listener, Endpoint { listen, router })) = internal {
                tracing::info!(%listen, "{} listening for its internal routes", self.name);
                serve(listener, router, self.tls, asked(&stopping)).await;
            }
        };
        // Both ports and the workers learn of the request at the same time.
        let stop = async {
            stop.await;
            shutdown.send_replace(true);
        };
        tokio::join!(public, internal, stop);
        for worker in workers {
            worker.await?;
        }
        Ok(())
    }
}
async fn bind(listen: SocketAddr) -> Result<TcpListener, String> {
    let listener = TcpListener::bind(listen).await;
    listener.map_err(|error| format!("cannot use {listen}: {error}"))
}
/// Ends when the service is asked to stop.
fn asked(stopping: &watch::Receiver<bool>) -> impl Future<Output = ()> + Send {
    let mut stopping = stopping.clone();
    async move {
        // Without a sender nobody can ask any more, which is the end as well.
        let _ = stopping.wait_for(|stop| *stop).await;
    }
}
