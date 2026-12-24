//! Builds the parts of a service from its configuration and joins them. Nothing here listens or runs:
//! `cli` takes the port first and starts the workers then.
//!
//! The regions share the listener, the SDK sessions and the limits of the process. Each has its own
//! protocol, accounts, observations and workers.

#[cfg(test)]
mod fixtures;
mod metrics;
mod region;
#[cfg(test)]
mod tests;
mod workers;

pub(crate) use region::for_command;
pub(crate) use workers::{master_updater, spawn_registry, WorkerSet};

use crate::config::{credentials, DeploymentConfig, VERSION};
use axum::Router;
use metrics::Install;
use sirius_core::error::AppError;
use sirius_global_sdk::SdkSessions;
use sirius_http::{
    access_log::AccessLog,
    bearer::Tokens,
    endpoints::{Endpoint, Routes},
    health,
    listener::{LoadedTls, TlsConfig},
    metrics::router as metrics_router,
};
use sirius_internal::health::Probes;
use sirius_master::admission::Gate;
use sirius_registry::Program;
use sirius_telemetry::metrics::Recorder;
use std::{error::Error, net::SocketAddr};

/// How `/health` and `sirius_build_info` name the services.
const API_NAME: &str = "sirius-api-proxy";
const REGISTRY_NAME: &str = "sirius-master-registry";

/// The service with everything that it needs to start.
pub(crate) struct Prepared {
    pub tls: Option<LoadedTls>,
    pub listen: SocketAddr,
    pub router: Router,
    /// The internal routes, when they have an address of their own.
    pub internal: Option<Endpoint>,
    pub workers: WorkerSet,
}

impl DeploymentConfig {
    /// Judges the configuration again, together with everything that it names, and builds the parts.
    /// With the section `metrics` this works once in a process.
    pub(crate) fn prepare(&self) -> Result<Prepared, Box<dyn Error>> {
        self.prepare_with(Recorder::install)
    }
    /// The same with something else to do with the recorder of the metrics.
    fn prepare_with(&self, install: Install) -> Result<Prepared, Box<dyn Error>> {
        self.validate().map_err(AppError::Settings)?;
        let process = self.process();
        let regions = self.regions();
        let accepted = credentials::separate(&regions, process.metrics);
        let accepted = accepted.map_err(AppError::Settings)?;
        let tls = process.tls.map(TlsConfig::load).transpose()?;
        // The parts below may write metrics as soon as they exist.
        let metrics = accepted
            .metrics
            .map(|token| metrics::record(API_NAME, install).map(|reader| (token, reader)))
            .transpose()?;
        // One SDK session per Global identity for the whole deployment (validated: every
        // region names the same state directory).
        let sdk_sessions = SdkSessions::open(
            regions
                .iter()
                .find_map(|r| r.config.global_login.as_ref())
                .and_then(|l| l.state_directory.as_deref()),
        )?;
        let mut routes = Routes {
            everywhere: health::router(API_NAME, VERSION),
            ..Routes::default()
        };
        let mut workers = WorkerSet::default();
        let mut refreshes = Vec::new();
        let mut probes = Vec::new();
        let internal = accepted
            .regions
            .iter()
            .map(|tokens| tokens.internal.full().to_owned());
        let internal = Tokens::from_iter(internal);
        for (profile, tokens) in regions.iter().zip(accepted.regions) {
            let name = profile.config.region.name();
            // What a part says about its start is about this region.
            let span = tracing::info_span!("region", region = name);
            let build = || region::build(profile, tokens, &sdk_sessions, &process);
            let region = span.in_scope(build)?;
            probes.push((name, region.probe()));
            routes = routes.merge(region.routes);
            workers.append(region.workers);
            refreshes.push(metrics::refresh_region(region.state));
        }
        if let Some(health) = process.region_health {
            // The answer is about all regions, and each of their operators may have it.
            let probes = Probes::from_iter(probes);
            health.open(&mut routes, move || probes.clone().document(), internal);
        }
        if let Some((token, reader)) = metrics {
            let scrape = metrics::scrape(reader, refreshes);
            routes.internal = routes.internal.merge(metrics_router(token, scrape));
        }
        let log = process.access_log.cloned().map(AccessLog::new);
        let log = log.transpose()?;
        let (public, internal) = routes.at(process.listen, process.internal_listen, log.as_ref());
        Ok(Prepared {
            tls,
            listen: public.listen,
            router: public.router,
            internal,
            workers,
        })
    }
}

/// The standalone registry instead of the regions, from its own configuration in the same steps:
/// the text, the secrets, their separation, and then the parts.
pub(crate) fn prepare_registry(
    config: &sirius_registry::Config,
) -> Result<sirius_registry::Prepared, AppError> {
    prepare_registry_behind(config, Gate::tables(), Recorder::install)
}
/// The same with `tables` instead of the gate that the whole process has for reads of single tables,
/// and with something else to do with the recorder of the metrics.
pub(crate) fn prepare_registry_behind(
    config: &sirius_registry::Config,
    tables: Gate,
    install: Install,
) -> Result<sirius_registry::Prepared, AppError> {
    config.validate()?;
    let secrets = credentials::registry(config)?;
    let reader = secrets.metrics.as_ref();
    let reader = reader
        .map(|_| metrics::record(REGISTRY_NAME, install))
        .transpose()?;
    let program = Program {
        service: REGISTRY_NAME,
        version: VERSION,
        tables,
        scrape: reader.map(|reader| metrics::scrape(reader, Vec::new())),
    };
    sirius_registry::prepare(config, secrets, program)
}
