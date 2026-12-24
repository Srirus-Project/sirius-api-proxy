//! Joins the parts of a registry. Nothing here listens or runs.
use crate::{
    config::{invalid, Backend, Config, OwnerConfig, Secrets, NOTIFY_SETTING},
    health as region_health, internal,
    notifier::Notifier,
    owner::{Owner, Settings},
    routes,
    source::Source,
};
use axum::Router;
use sirius_core::{error::AppError, problems::ConfigProblem};
use sirius_http::{
    access_log::AccessLog,
    compression,
    endpoints::{Endpoint, Routes},
    health,
    listener::LoadedTls,
    metrics::{self, Scrape},
};
use sirius_internal::{health::Probes, paths};
use sirius_master::admission::Gate;
use std::{net::SocketAddr, sync::Arc};

/// What a registry cannot know about the program that it is part of.
pub struct Program {
    /// How `/health` names the service, and the version of the program.
    pub service: &'static str,
    pub version: &'static str,
    /// Admits the reads of single tables.
    pub tables: Gate,
    /// What `/metrics` answers. Needed if the configuration has that section, and unused without it.
    pub scrape: Option<Scrape>,
}

pub struct Prepared {
    pub listen: SocketAddr,
    pub tls: Option<LoadedTls>,
    pub router: Router,
    /// The internal routes, when they have an address of their own.
    pub internal: Option<Endpoint>,
    pub owner: Option<Arc<Owner>>,
    pub notifier: Option<Notifier>,
}

/// Judges the text of `config` again and builds the parts. `secrets` are those of `config`; whether
/// they may be the same is for the caller to decide before.
pub fn prepare(config: &Config, secrets: Secrets, program: Program) -> Result<Prepared, AppError> {
    config.validate()?;
    let tls = config
        .tls
        .as_ref()
        .map(|t| t.load())
        .transpose()
        .map_err(|error| ConfigProblem::new("tls", error.to_string()))?;
    let source = Arc::new(Source::new(&config.backend, config.scope.clone())?);
    let owner = match &config.owner {
        Some(policy) => Some(build_owner(config, policy, secrets.source)?),
        None => None,
    };
    let notifier = match &config.notify {
        Some(policy) => Some(Notifier::new(
            policy,
            &secrets.consumers,
            source.clone(),
            owner.clone(),
        )?),
        None => None,
    };
    // The documents about the health, `/metrics` and the internal owner routes below stay identity.
    let consumers = compression::wrap(
        routes::router(source, program.tables, secrets.token),
        config.http_compression.as_ref(),
    );
    let prefix = paths::public(config.scope.region, config.regional_paths) + "/master-data";
    let mut routes = Routes {
        everywhere: health::router(program.service, program.version),
        public: Router::new().nest(&prefix, consumers),
        internal: Router::new(),
    };
    if let Some(health) = config.region_health {
        let probe = region_health::probe(owner.clone());
        let probes = Probes::from_iter([(config.scope.region.name(), probe)]);
        let tokens = secrets.internal.iter();
        let tokens = tokens.map(|tokens| tokens.full().to_owned()).collect();
        health.open(&mut routes, move || probes.clone().document(), tokens);
    }
    if let Some(owner) = &owner {
        let tokens = secrets.internal.ok_or_else(invalid)?;
        for _ in tokens.narrowed() {
            tracing::info!(
                event = "internal_token_narrow",
                region = config.scope.region.name(),
                setting = NOTIFY_SETTING,
                "Internal route has a token of its own"
            );
        }
        let notices = notifier.as_ref().map(Notifier::status);
        routes.internal = routes.internal.nest(
            &paths::internal(config.scope.region, config.regional_paths),
            internal::router(owner.clone(), notices, &tokens),
        );
    }
    if let Some(token) = secrets.metrics {
        let scrape = program.scrape.ok_or_else(invalid)?;
        routes.internal = routes.internal.merge(metrics::router(token, scrape));
    }
    let log = config.access_log.clone().map(AccessLog::new).transpose();
    let log = log.map_err(|error| ConfigProblem::new("access_log", error.to_string()))?;
    let (public, internal) = routes.in_region(config.scope.region.name()).at(
        config.listen,
        config.internal_listen,
        log.as_ref(),
    );
    Ok(Prepared {
        listen: public.listen,
        tls,
        router: public.router,
        internal,
        owner,
        notifier,
    })
}

/// The owner writes into the served directory, or into one beside the served database.
fn build_owner(
    config: &Config,
    policy: &OwnerConfig,
    source_token: Option<String>,
) -> Result<Arc<Owner>, AppError> {
    let (directory, database) = match &config.backend {
        Backend::Files { directory } => (Some(directory), None),
        Backend::Postgres { connection } => (policy.staging_directory.as_ref(), Some(connection)),
    };
    Owner::new(Settings {
        policy: policy.clone(),
        scope: config.scope.clone(),
        directory: directory.ok_or_else(invalid)?.clone(),
        database: database.cloned(),
        source_token,
    })
}
