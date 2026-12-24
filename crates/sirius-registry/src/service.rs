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
    health::{self, regions::Access},
    listener::LoadedTls,
    metrics::{self, Scrape},
    request_id,
};
use sirius_internal::paths;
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
    let routes = compression::wrap(
        routes::router(source, program.tables, secrets.token),
        config.http_compression.as_ref(),
    );
    let prefix = paths::public(config.scope.region, config.regional_paths) + "/master-data";
    let mut router = health::router(program.service, program.version).nest(&prefix, routes);
    if let Some(health) = &config.region_health {
        let tokens = match health.access {
            Access::Public => None,
            Access::Internal => {
                let tokens = secrets.internal.iter();
                Some(tokens.map(|tokens| tokens.full().to_owned()).collect())
            }
        };
        let region = config.scope.region;
        router = router.merge(region_health::router(region, owner.clone(), tokens));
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
        router = router.nest(
            &paths::internal(config.scope.region, config.regional_paths),
            internal::router(owner.clone(), notices, &tokens),
        );
    }
    if let Some(token) = secrets.metrics {
        let scrape = program.scrape.ok_or_else(invalid)?;
        router = router.merge(metrics::router(token, scrape));
    }
    router = request_id::in_region(router, config.scope.region.name());
    if let Some(log) = &config.access_log {
        router = AccessLog::new(log.clone())
            .map_err(|error| ConfigProblem::new("access_log", error.to_string()))?
            .wrap(router);
    }
    Ok(Prepared {
        listen: config.listen,
        tls,
        router: request_id::wrap(router),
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
