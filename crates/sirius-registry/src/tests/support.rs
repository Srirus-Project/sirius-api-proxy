//! Registries with synthetic snapshots, and the services on both sides of them.

use crate::{fixtures, Config, Owner, Prepared, Program};
use serde_json::Value;
use sirius_core::{error::AppError, scope::Scope};
use sirius_master::{admission::Gate, fixtures::registry_scope, published};
use sirius_master_pipeline::{
    fixtures as pipeline,
    hub::{PublicationHub, Workers},
    notify,
    sync::{self, Syncer},
};
use sirius_testkit::{env::TempEnv, postgres};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

/// What `/health` shows here: this crate knows neither value itself.
pub(super) const SERVICE: &str = "some-registry";
pub(super) const VERSION: &str = "1.2.3";
/// What `/metrics` answers here.
pub(super) const SCRAPED: &str = "some_metric 1\n";

/// As the program does it, apart from its rules about equal credentials.
pub(super) fn prepare_registry(cfg: &Config) -> Result<Prepared, AppError> {
    prepare_registry_with(cfg, Gate::tables())
}
/// The same with a gate that the test holds.
pub(super) fn prepare_registry_with(cfg: &Config, tables: Gate) -> Result<Prepared, AppError> {
    cfg.validate()?;
    crate::prepare(cfg, cfg.secrets()?, program(tables))
}
pub(super) fn program(tables: Gate) -> Program {
    Program {
        service: SERVICE,
        version: VERSION,
        tables,
        scrape: Some(Arc::new(|| Box::pin(async { SCRAPED.into() }))),
    }
}

pub(super) fn standalone_registry_config(directory: PathBuf) -> Config {
    let token = TempEnv::new("SIRIUS_REGISTRY_TEST", "owner-read").keep();
    fixtures::files_config(registry_scope(), directory, token)
}
pub(super) fn registry_owner_config(origin: String, directory: PathBuf) -> Config {
    let mut cfg = standalone_registry_config(directory);
    std::env::set_var(&cfg.token_env, "registry-read");
    let admin = TempEnv::new("SIRIUS_REGISTRY_ADMIN", "registry-admin").keep();
    cfg.owner = Some(fixtures::owner_config(sync_policy(origin), admin));
    cfg
}
/// Reads with the token of [`standalone_registry_config`].
fn sync_policy(origin: String) -> sync::Config {
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    pipeline::sync_policy(origin, token)
}
pub(super) fn notification_policy(origin: String) -> notify::Config {
    let token = TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep();
    pipeline::notification_policy(origin, token)
}
/// The server of the ignored tests.
pub(super) fn test_database() -> sirius_master_db::Config {
    let mut config = sirius_master_db::fixtures::local_config(
        postgres::DATABASE,
        postgres::USER,
        postgres::PASSWORD_ENV,
    );
    config.port = postgres::port();
    config
}

/// A service that installs what the registry at `origin` serves, as a region does it.
pub(super) fn consumer(origin: String, scope: Scope, directory: PathBuf) -> Arc<Syncer> {
    let workers = Workers {
        sync: true,
        ..Default::default()
    };
    let hub = Arc::new(PublicationHub::new(scope.clone(), workers));
    let policy = sync_policy(origin);
    let settings = sync::Settings {
        token: policy.token().unwrap(),
        policy,
        scope,
        directory,
        retention: None,
    };
    Syncer::new(settings, Some(hub)).unwrap()
}

pub(super) fn served_hash(directory: &Path) -> String {
    let document = published::manifest(directory, None, registry_scope()).unwrap();
    let value: Value = serde_json::from_slice(&document.bytes).unwrap();
    value["content_sha256"].as_str().unwrap().to_owned()
}

pub(super) async fn registry_owner_wait(owner: &Owner, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = owner.status().await;
            if value["status"] == status {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
