//! `registry-serve`: the standalone Master registry, with a configuration file and a log of its own.
use super::{log_failure, service::Service, Outcome};
use crate::{
    assembly,
    config::{read_registry, warn_deprecated_alias},
};
use sirius_http::shutdown::shutdown_signal;
use sirius_registry::Config;
use std::{future::Future, path::Path};

pub async fn serve(args: &[&str]) -> Outcome {
    let [file] = args else {
        return Err("usage: sirius-api-proxy registry-serve REGISTRY_CONFIG".into());
    };
    let stop = shutdown_signal();
    let config = read_registry(Path::new(file))?;
    let _logging = config.logging.clone().unwrap_or_default().init()?;
    let result = run(&config, stop).await;
    if let Err(error) = &result {
        log_failure(&**error);
    }
    result
}

async fn run(config: &Config, stop: impl Future<Output = ()> + Send) -> Outcome {
    warn_deprecated_alias();
    let prepared = assembly::prepare_registry(config)?;
    let region = config.scope.region;
    let (owner, notifier) = (prepared.owner, prepared.notifier);
    Service {
        name: "Sirius Master registry",
        listen: prepared.listen,
        router: prepared.router,
        internal: prepared.internal,
        tls: prepared.tls,
    }
    .run(
        |stopping| assembly::spawn_registry(region, owner, notifier, &stopping),
        stop,
    )
    .await
}
