//! Builds the parts of a service from its configuration and joins them. Nothing here listens or runs:
//! `cli` takes the port first and starts the workers then.
//!
//! The regions share the listener, the SDK sessions and the limits of the process. Each has its own
//! protocol, accounts, observations and workers.

#[cfg(test)]
mod fixtures;
mod region;
#[cfg(test)]
mod tests;
mod workers;

pub(crate) use region::for_command;
pub(crate) use workers::{master_updater, spawn_registry, WorkerSet};

use crate::config::{credentials, DeploymentConfig, VERSION};
use axum::Router;
use sirius_core::error::AppError;
use sirius_global_sdk::SdkSessions;
use sirius_http::{
    access_log::AccessLog,
    health,
    listener::{LoadedTls, TlsConfig},
    request_id,
};
use sirius_master::admission::Gate;
use sirius_registry::Program;
use std::{error::Error, net::SocketAddr};

/// The service with everything that it needs to start.
pub(crate) struct Prepared {
    pub tls: Option<LoadedTls>,
    pub listen: SocketAddr,
    pub router: Router,
    pub workers: WorkerSet,
}

impl DeploymentConfig {
    /// Judges the configuration again, together with everything that it names, and builds the parts.
    pub(crate) fn prepare(&self) -> Result<Prepared, Box<dyn Error>> {
        self.validate()?;
        self.check_environment()?;
        let process = self.process();
        let tls = process.tls.map(TlsConfig::load).transpose()?;
        let configs = self.regions();
        let inbound = credentials::separate(&configs)?;
        // One SDK session per Global identity for the whole deployment (validated: every
        // region names the same state directory).
        let sdk_sessions = SdkSessions::open(
            configs
                .iter()
                .find_map(|c| c.global_login.as_ref())
                .and_then(|l| l.state_directory.as_deref()),
        )?;
        let mut router = health::router("sirius-api-proxy", VERSION);
        let mut workers = WorkerSet::default();
        for (config, tokens) in configs.into_iter().zip(inbound) {
            // What a part says about its start is about this region.
            let span = tracing::info_span!("region", region = config.region.name());
            let build = || region::build(config, tokens, &sdk_sessions, &process);
            let region = span.in_scope(build)?;
            router = router.merge(region.router);
            workers.append(region.workers);
        }
        if let Some(config) = process.access_log {
            router = AccessLog::new(config.clone())?.wrap(router);
        }
        Ok(Prepared {
            tls,
            listen: process.listen,
            router: request_id::wrap(router),
            workers,
        })
    }
}

/// The standalone registry instead of the regions, from its own configuration in the same steps:
/// the text, the secrets, their separation, and then the parts.
pub(crate) fn prepare_registry(
    config: &sirius_registry::Config,
) -> Result<sirius_registry::Prepared, AppError> {
    prepare_registry_behind(config, Gate::tables())
}
/// The same with `tables` instead of the gate that the whole process has for reads of single tables.
pub(crate) fn prepare_registry_behind(
    config: &sirius_registry::Config,
    tables: Gate,
) -> Result<sirius_registry::Prepared, AppError> {
    config.validate()?;
    let secrets = config.secrets()?;
    credentials::registry(config, &secrets)?;
    let program = Program {
        service: "sirius-master-registry",
        version: VERSION,
        tables,
    };
    sirius_registry::prepare(config, secrets, program)
}
