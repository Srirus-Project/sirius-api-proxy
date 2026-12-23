//! The standalone registry and what it serves.

use crate::tests::support::{master_sync_settings, registry_scope};
use serde_json::Value;

pub(crate) fn standalone_registry_config(
    directory: std::path::PathBuf,
) -> crate::registry_service::Config {
    let token_env = format!("SIRIUS_REGISTRY_TEST_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&token_env, "owner-read");
    crate::registry_service::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        token_env,
        scope: registry_scope(),
        regional_paths: false,
        backend: crate::registry_service::Backend::Files { directory },
        owner: None,
        notify: None,
        tls: None,
        logging: None,
        access_log: None,
        http_compression: None,
    }
}

pub(crate) fn registry_owner_config(
    origin: String,
    directory: std::path::PathBuf,
) -> crate::registry_service::Config {
    let mut cfg = standalone_registry_config(directory);
    std::env::set_var(&cfg.token_env, "registry-read");
    let internal = format!("SIRIUS_REGISTRY_ADMIN_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&internal, "registry-admin");
    cfg.owner = Some(crate::registry_owner::Config {
        source: Some(master_sync_settings(origin)),
        local_interval_seconds: None,
        internal_token_env: internal,
        staging_directory: None,
        retention: None,
    });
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
