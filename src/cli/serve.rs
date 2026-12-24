//! The program without arguments: the API of every configured region.
use super::{
    service::{stop_signal, Service},
    Outcome,
};
use crate::config;

pub async fn run() -> Outcome {
    let prepared = config::read()?.prepare()?;
    let workers = prepared.workers;
    Service {
        name: "Sirius API Proxy",
        listen: prepared.listen,
        router: prepared.router,
        tls: prepared.tls,
    }
    .run(|stopping| workers.spawn(&stopping), stop_signal())
    .await
}
