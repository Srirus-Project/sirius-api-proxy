//! The program without arguments: the API of every configured region.
use super::{service::Service, Outcome};
use crate::config;
use sirius_http::shutdown::shutdown_signal;

pub async fn run() -> Outcome {
    let stop = shutdown_signal();
    let prepared = config::read()?.prepare()?;
    let workers = prepared.workers;
    Service {
        name: "Sirius API Proxy",
        listen: prepared.listen,
        router: prepared.router,
        internal: prepared.internal,
        tls: prepared.tls,
    }
    .run(|stopping| workers.spawn(&stopping), stop)
    .await
}
