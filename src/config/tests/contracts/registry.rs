//! The configuration of `registry-serve`: `config/registry.yaml` names every key,
//! `config/defaults.json` says what a missing one means.

use super::{
    keys::{assert_every_key_is_named, assert_read, defaults, documents, never_changed, Document},
    sections::{self as sections, fields},
};
use crate::{
    assembly::{prepare_registry, prepare_registry_behind},
    config::fixtures::{master_database_config, standalone_registry_config},
};
use serde_json::{json, Value};
use sirius_master::admission::Gate;
use sirius_master_db::Config as Connection;
use sirius_registry::{Backend, Config};
use sirius_testkit::contracts::assert_recorded;

fn registry(c: &Config) -> Value {
    fields!(c, Config {
        listen,
        internal_listen,
        token_env,
        scope,
        regional_paths,
        backend = match backend {
            Backend::Files { directory } => json!({"kind": "files", "directory": directory}),
            Backend::Postgres { connection } => json!({
                "kind": "postgres",
                "connection": sections::database(connection),
            }),
        },
        owner = owner.as_ref().map(|c| {
            fields!(c, sirius_registry::OwnerConfig {
                source = source.as_ref().map(sections::master_sync),
                local_interval_seconds,
                internal_token_env,
                internal_token_envs = fields!(internal_token_envs, sirius_registry::InternalTokenEnvs {
                    master_notify,
                }),
                staging_directory,
                retention = retention.as_ref().map(sections::retention),
            })
        }),
        notify = notify.as_ref().map(sections::master_notify),
        tls = tls.as_ref().map(sections::tls),
        logging = logging.as_ref().map(sections::logging),
        access_log = access_log.as_ref().map(sections::access_log),
        http_compression = http_compression.as_ref().map(sections::http_compression),
        metrics = metrics.as_ref().map(sections::metrics),
        region_health = region_health.as_ref().map(sections::region_health),
    })
}
fn read_registry(value: Value) -> Result<Value, String> {
    serde_json::from_value(value)
        .map(|c| registry(&c))
        .map_err(|e| e.to_string())
}
fn registry_documents() -> Vec<Document> {
    documents("config/registry.yaml")
        .iter()
        .map(|text| Document {
            section: "registry",
            value: yaml_serde::from_str(text).unwrap(),
            read: read_registry,
        })
        .collect()
}

#[test]
fn registry_yaml_names_every_key() {
    assert!(assert_every_key_is_named(&registry_documents()).is_empty());
    // The loopback exception excludes the root certificate.
    assert_eq!(
        never_changed(&registry_documents()),
        ["backend.connection.plaintext_loopback"]
    );
}
#[tokio::test]
async fn registry_yaml_is_read_into_its_fields() {
    for name in [
        "",
        "DATABASE_",
        "SOURCE_",
        "INTERNAL_",
        "CONSUMER_",
        "METRICS_",
        "MASTER_NOTIFY_",
    ] {
        for kind in ["TOKEN", "PASSWORD"] {
            std::env::set_var(
                format!("CONTRACT_REGISTRY_{name}{kind}"),
                format!("contract-{name}{kind}"),
            );
        }
    }
    let texts = documents("config/registry.yaml");
    assert_eq!(texts.len(), 2);
    for (text, document) in texts.iter().zip(registry_documents()) {
        let mut config: Config = yaml_serde::from_str(text).unwrap();
        assert_read(&document.value, &registry(&config), "");
        // Preparing them would need a private key file and create a log file.
        if let Some(tls) = config.tls.take() {
            tls.validate().unwrap();
        }
        if let Some(log) = config.access_log.take() {
            log.validate().unwrap();
        }
        // The recorder of the metrics stays with it, because this process can have only one.
        let prepared = prepare_registry_behind(&config, Gate::tables(), |_| Ok(()));
        assert!(prepared.is_ok(), "{}", config.listen);
    }
}
/// The whole text is judged before the first secret is read, so a fault in it is named even when no
/// variable is set.
#[test]
fn registry_yaml_is_judged_without_its_variables() {
    let mut config = standalone_registry_config("master".into());
    let mut connection = master_database_config();
    config.token_env = "CONTRACT_REGISTRY_UNSET".into();
    connection.password_env = "CONTRACT_REGISTRY_UNSET_PASSWORD".into();
    let refusal = |connection: &Connection| {
        let mut config = config.clone();
        config.backend = Backend::Postgres {
            connection: connection.clone(),
        };
        let refused = prepare_registry(&config).err();
        (config.validate().is_ok(), refused.unwrap().to_string())
    };
    // Everything that is missing is named at once.
    let missing = "invalid configuration:\n\
                   token_env: environment variable CONTRACT_REGISTRY_UNSET is not set\n\
                   backend.connection.password_env: environment variable \
                   CONTRACT_REGISTRY_UNSET_PASSWORD is not set";
    assert_eq!(refusal(&connection), (true, missing.into()));
    for name in ["", "bad name!", &"A".repeat(129)] {
        connection.password_env = name.into();
        let (accepted, text) = refusal(&connection);
        let start = "invalid configuration: backend.connection.password_env: ";
        assert!(!accepted && text.starts_with(start), "{text}");
        assert!(name.is_empty() || !text.contains(name), "{text}");
    }
}
#[test]
fn registry_defaults_are_recorded() {
    let defaults = defaults(&registry_documents());
    assert_eq!(Vec::from_iter(defaults.keys()), [&"registry"]);
    for (section, keys) in defaults {
        assert_recorded("config/defaults.json", section, &keys.into());
    }
}
