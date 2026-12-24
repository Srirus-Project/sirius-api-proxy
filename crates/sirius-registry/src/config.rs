//! The configuration file of a registry and the credentials that it names.
use serde::{de::Error, Deserialize, Deserializer};
use sirius_core::{
    error::AppError,
    problems::{collect, gather, ConfigProblems, Problems},
    scope::Scope,
};
use sirius_http::{
    access_log, compression, endpoints,
    health::regions::{self, Access},
    listener::TlsConfig,
    metrics,
};
use sirius_internal::capability::{Capability, InternalTokens};
use sirius_master::retention::Retention;
use sirius_master_db as db;
use sirius_master_pipeline::{notify, sync};
use std::{net::SocketAddr, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    /// An address of their own for the internal routes; absent they are at `listen`, too.
    pub internal_listen: Option<SocketAddr>,
    pub token_env: String,
    #[serde(deserialize_with = "sirius_core::scope::config_scope")]
    pub scope: Scope,
    #[serde(default)]
    pub regional_paths: bool,
    #[serde(deserialize_with = "backend")]
    pub backend: Backend,
    pub owner: Option<OwnerConfig>,
    /// Outbound update hints to consumers after the served state changes.
    pub notify: Option<notify::Config>,
    pub tls: Option<TlsConfig>,
    pub logging: Option<sirius_telemetry::Config>,
    pub access_log: Option<access_log::Config>,
    /// Opt-in negotiated gzip/zstd for the public Master routes only.
    pub http_compression: Option<compression::Config>,
    /// Opens `GET /metrics`; absent there is no such route.
    pub metrics: Option<metrics::Config>,
    /// Opens `GET /health/regions`; absent there is no such route.
    pub region_health: Option<regions::Config>,
}
#[derive(Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Backend {
    Files { directory: PathBuf },
    Postgres { connection: db::Config },
}
/// What is wrong inside a section with variants is reported without its place, so this names at least
/// the section.
fn backend<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Backend, D::Error> {
    let backend = Backend::deserialize(deserializer);
    backend.map_err(|error| D::Error::custom(format_args!("backend: {error}")))
}
impl Config {
    /// Judges the text alone: no variable is read.
    pub fn validate(&self) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems))?)
    }
    pub fn check(&self, problems: &mut Problems) {
        endpoints::check(problems, self.listen, self.internal_listen);
        problems.within("scope", |problems| {
            problems.unless(
                self.scope.region.master_supported(),
                "region",
                "must be a region with a Master",
            );
            let environment = &self.scope.environment;
            let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
            problems.unless(
                (1..=256).contains(&environment.len()) && environment.bytes().all(plain),
                "environment",
                "must have 1 to 256 letters, digits and hyphens",
            );
        });
        problems.variable("token_env", &self.token_env, 128);
        if let Some(log) = &self.logging {
            for (setting, message) in log.problems() {
                problems.push(&format!("logging.{setting}"), message);
            }
        }
        if let Some(tls) = &self.tls {
            problems.within("tls", |problems| tls.check(problems));
        }
        if let Some(log) = &self.access_log {
            problems.within("access_log", |problems| log.check(problems));
        }
        if let Some(metrics) = &self.metrics {
            problems.within("metrics", |problems| metrics.check(problems));
        }
        if let Some(health) = &self.region_health {
            problems.unless(
                health.access == Access::Public || self.owner.is_some(),
                "region_health.access",
                "is internal, which needs an owner: its token opens the route",
            );
        }
        match &self.backend {
            Backend::Files { directory } => problems.unless(
                !directory.as_os_str().is_empty(),
                "backend.directory",
                "must not be empty",
            ),
            Backend::Postgres { connection } => {
                problems.within("backend.connection", |problems| connection.check(problems));
            }
        }
        if let Some(owner) = &self.owner {
            // Only a database needs a directory beside the served one.
            let staged = matches!(self.backend, Backend::Postgres { .. });
            problems.within("owner", |problems| {
                if let Some(source) = &owner.source {
                    problems.within("source", |problems| source.check(problems));
                }
                problems.variable("internal_token_env", &owner.internal_token_env, 128);
                if let Some(name) = &owner.internal_token_envs.master_notify {
                    problems.variable("internal_token_envs.master_notify", name, 128);
                }
                problems.unless(
                    owner.staging_directory.is_some() == staged,
                    "staging_directory",
                    "is needed by the postgres backend and by no other one",
                );
                owner.check(problems);
            });
        }
        if let Some(policy) = &self.notify {
            problems.within("notify", |problems| {
                policy.check_policy(problems, &self.scope);
            });
        }
    }
    /// Reads the tokens that callers present and those that this service sends, and names every
    /// one that is missing. The password of the database is read for every connection.
    pub fn secrets(&self) -> Result<Secrets, ConfigProblems> {
        gather(|problems| {
            let token = inbound(problems, "token_env", &self.token_env);
            let internal = self.owner.as_ref().map(|owner| {
                let name = &owner.internal_token_env;
                let full = inbound(problems, "owner.internal_token_env", name);
                let narrow = owner.internal_token_envs.master_notify.as_ref();
                let narrow = narrow.map(|name| {
                    let token = inbound(problems, NOTIFY_SETTING, name)?;
                    Some((Capability::MasterNotify, token))
                });
                let narrow = read(narrow)?.into_iter().collect();
                Some(InternalTokens::new(full?, narrow))
            });
            let source = self.owner.as_ref().and_then(|owner| owner.source.as_ref());
            let source = source.map(|source| problems.keep("owner.source", source.token()));
            let consumers = self.notify.as_ref();
            let consumers = consumers.map(|policy| problems.keep("notify", policy.tokens()));
            let metrics = self.metrics.as_ref();
            let metrics = metrics.map(|metrics| problems.keep("metrics", metrics.token()));
            Some(Secrets {
                token: token?,
                internal: read(internal)?,
                source: read(source)?,
                consumers: read(consumers)?.unwrap_or_default(),
                metrics: read(metrics)?,
            })
        })
    }
}
/// The setting of the token that only announces snapshots.
pub(crate) const NOTIFY_SETTING: &str = "owner.internal_token_envs.master_notify";
/// The token that callers present for the setting `key`.
fn inbound(problems: &mut Problems, key: &str, name: &str) -> Option<String> {
    let token = problems.secret(key, name)?;
    problems.holds(
        token.len() <= 4096 && token.bytes().all(|b| b.is_ascii_graphic()),
        key,
        name,
        "must hold 1 to 4096 visible ASCII characters without spaces",
    );
    Some(token)
}
/// Turns a setting that is there without its secret into [`None`].
fn read<T>(secret: Option<Option<T>>) -> Option<Option<T>> {
    match secret {
        Some(secret) => secret.map(Some),
        None => Some(None),
    }
}
pub(crate) fn invalid() -> AppError {
    AppError::Config("invalid standalone registry configuration")
}

/// The variables of the internal tokens that open one route each. Of the routes that a token can be for
/// alone, a registry has only this one.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InternalTokenEnvs {
    pub master_notify: Option<String>,
}
/// The section `owner`: this registry writes what it serves.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerConfig {
    pub source: Option<sync::Config>,
    /// Local-only reconciliation interval; rejected when a source is configured.
    pub local_interval_seconds: Option<u64>,
    pub internal_token_env: String,
    /// Beside the token above, which opens every route of the owner.
    #[serde(default)]
    pub internal_token_envs: InternalTokenEnvs,
    /// Required for PostgreSQL; file backends use their serving directory.
    pub staging_directory: Option<PathBuf>,
    /// Retention of the directory this owner writes (the files backend directory or
    /// `staging_directory`). Requires `source`: only synchronization writes snapshots here.
    #[serde(default)]
    pub retention: Option<Retention>,
}
impl OwnerConfig {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        Ok(collect(|problems| self.check(problems))?)
    }
    /// The source and the names of variables are left to [`Config::check`].
    fn check(&self, problems: &mut Problems) {
        problems.unless(
            self.source.is_none() || self.local_interval_seconds.is_none(),
            "local_interval_seconds",
            "is only for an owner without a source",
        );
        if self.source.is_none() {
            let interval = self.interval_seconds();
            problems.range("local_interval_seconds", interval, 60..=86_400);
        }
        if let Some(retention) = &self.retention {
            problems.unless(self.source.is_some(), "retention", "needs a source");
            problems.within("retention", |problems| retention.check(problems));
        }
    }
    pub(crate) fn interval_seconds(&self) -> u64 {
        match &self.source {
            Some(source) => source.interval_seconds,
            None => self.local_interval_seconds.unwrap_or(300),
        }
    }
}

/// The credentials of a registry, beside the password of its database. Deliberately not Debug.
pub struct Secrets {
    /// Opens the public routes.
    pub token: String,
    /// Opens the routes of the owner, if there is one.
    pub internal: Option<InternalTokens>,
    /// For the service that the owner reads from.
    pub source: Option<String>,
    /// One for every target of `notify`.
    pub consumers: Vec<String>,
    /// Opens `/metrics`, if the configuration has that section.
    pub metrics: Option<String>,
}
