//! The standalone registry and what it serves.

use crate::{
    assembly::prepare_registry_behind,
    tests::support::{master_sync_settings, registry_scope},
};
use serde_json::Value;
use sirius_master::admission::Gate;
use sirius_registry::{fixtures, Config, Prepared};
use sirius_testkit::env::TempEnv;
use std::path::PathBuf;

/// As `registry-serve` does it.
pub(crate) use crate::assembly::prepare_registry;

/// The same with a gate that the test holds.
pub(crate) fn prepare_registry_with(cfg: &Config, tables: Gate) -> Prepared {
    prepare_registry_behind(cfg, tables).unwrap()
}

pub(crate) fn standalone_registry_config(directory: PathBuf) -> Config {
    let token = TempEnv::new("SIRIUS_REGISTRY_TEST", "owner-read").keep();
    fixtures::files_config(registry_scope(), directory, token)
}

pub(crate) fn registry_owner_config(origin: String, directory: PathBuf) -> Config {
    let mut cfg = standalone_registry_config(directory);
    std::env::set_var(&cfg.token_env, "registry-read");
    let admin = TempEnv::new("SIRIUS_REGISTRY_ADMIN", "registry-admin").keep();
    cfg.owner = Some(fixtures::owner_config(master_sync_settings(origin), admin));
    cfg
}

pub(crate) fn try_served_hash(directory: &std::path::Path) -> Option<String> {
    let document = crate::master_registry::manifest(directory, None, registry_scope()).ok()?;
    let value: Value = serde_json::from_slice(&document.bytes).ok()?;
    value["content_sha256"].as_str().map(str::to_owned)
}

pub(crate) fn served_hash(directory: &std::path::Path) -> String {
    try_served_hash(directory).unwrap()
}
