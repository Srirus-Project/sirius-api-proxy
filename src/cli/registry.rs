//! `registry-serve`: the standalone Master registry, with a configuration file and a log of its own.
use super::{service::Service, Outcome};
use crate::{assembly, config::warn_deprecated_alias};
use sirius_http::shutdown::shutdown_signal;
use sirius_registry::Config;
use std::path::Path;

pub async fn serve(args: &[&str]) -> Outcome {
    let [file] = args else {
        return Err("usage: sirius-api-proxy registry-serve REGISTRY_CONFIG".into());
    };
    let stop = shutdown_signal();
    let config = Config::load(Path::new(file))?;
    let _logging = config.logging.clone().unwrap_or_default().init()?;
    warn_deprecated_alias();
    let prepared = assembly::prepare_registry(&config)?;
    let (owner, notifier) = (prepared.owner, prepared.notifier);
    Service {
        name: "Sirius Master registry",
        listen: prepared.listen,
        router: prepared.router,
        tls: prepared.tls,
    }
    .run(
        |stopping| {
            let notifier = notifier.map(|n| tokio::spawn(n.run(stopping.clone())));
            let owner = owner.map(|o| tokio::spawn(o.run(stopping)));
            owner.into_iter().chain(notifier).collect()
        },
        stop,
    )
    .await
}
