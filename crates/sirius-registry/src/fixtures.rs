//! Configurations for tests. The caller sets the variables that hold their secrets.

use crate::{Backend, Config, OwnerConfig};
use sirius_core::scope::Scope;
use sirius_master_pipeline::sync;
use std::path::PathBuf;

/// Serves the snapshots in `directory` and has neither an owner nor consumers.
pub fn files_config(scope: Scope, directory: PathBuf, token_env: String) -> Config {
    Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        internal_listen: None,
        token_env,
        scope,
        regional_paths: false,
        backend: Backend::Files { directory },
        owner: None,
        notify: None,
        tls: None,
        logging: None,
        access_log: None,
        http_compression: None,
        metrics: None,
        region_health: None,
    }
}

/// An owner that reads from `source` and writes into the served directory.
pub fn owner_config(source: sync::Config, internal_token_env: String) -> OwnerConfig {
    OwnerConfig {
        source: Some(source),
        local_interval_seconds: None,
        internal_token_env,
        internal_token_envs: Default::default(),
        staging_directory: None,
        retention: None,
    }
}
