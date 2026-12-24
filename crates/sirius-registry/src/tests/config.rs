//! The configuration file, its section `owner` and the credentials that it names.

use super::support::{
    notification_policy, program, registry_owner_config, standalone_registry_config,
};
use crate::{
    owner::{Owner, Settings},
    prepare, Backend, Config, OwnerConfig, Program,
};
use sirius_core::{error::AppError, region::Region};
use sirius_http::{access_log, listener::TlsConfig, metrics};
use sirius_master::{admission::Gate, fixtures::registry_scope, retention::Retention};
use sirius_testkit::env::TempEnv;
use std::path::PathBuf;

/// What an operator reads about most mistakes.
const GENERIC: &str = "invalid standalone registry configuration";
const FILE: &str = "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: Android}\nbackend: {kind: files, directory: m}\n";

fn refusal<T>(result: Result<T, AppError>) -> &'static str {
    match result.err() {
        Some(AppError::Config(text)) => text,
        Some(other) => panic!("{other}"),
        None => "",
    }
}
fn owned() -> Config {
    registry_owner_config("http://127.0.0.1:9".into(), "master".into())
}
/// An owner that publishes what somebody else installs.
fn local() -> Config {
    let mut c = owned();
    c.owner.as_mut().unwrap().source = None;
    c
}

/// None of the names is looked up: the text is judged without the environment.
#[test]
fn every_part_of_the_text_has_its_bounds() {
    fn owner(c: &mut Config) -> &mut OwnerConfig {
        c.owner.as_mut().unwrap()
    }
    fn database(password_env: &str) -> Backend {
        let mut connection = sirius_master_db::fixtures::local_config("registry", "reader", "X");
        connection.password_env = password_env.into();
        Backend::Postgres { connection }
    }
    type Change = fn(&mut Config);
    let accepted: [Change; 9] = [
        |_| {},
        |c| c.scope.region = Region::Hk,
        |c| c.scope.environment = "a".repeat(256),
        |c| c.token_env = "A_1".into(),
        |c| c.token_env = "A".repeat(128),
        |c| {
            c.backend = database("X");
            owner(c).staging_directory = Some("staging".into());
        },
        |c| {
            c.backend = database("X");
            c.owner = None;
        },
        |c| {
            owner(c).source = None;
            owner(c).local_interval_seconds = Some(86400);
        },
        |c| c.notify = Some(notification_policy("http://127.0.0.1:9".into())),
    ];
    for (i, change) in accepted.into_iter().enumerate() {
        let mut c = owned();
        change(&mut c);
        assert_eq!(refusal(c.validate()), "", "accepted {i}");
    }
    let generic: [Change; 15] = [
        |c| c.scope.region = Region::Cn,
        |c| c.scope.environment = String::new(),
        |c| c.scope.environment = "a".repeat(257),
        |c| c.scope.environment = "a/b".into(),
        |c| c.token_env = String::new(),
        |c| c.token_env = "A".repeat(129),
        |c| c.token_env = "A-B".into(),
        |c| {
            c.logging = Some(sirius_telemetry::Config {
                queue_capacity: 0,
                ..Default::default()
            })
        },
        |c| {
            c.tls = Some(TlsConfig {
                certificate_file: "certificate.pem".into(),
                private_key_file: PathBuf::new(),
                handshake_timeout_ms: 10_000,
            })
        },
        |c| {
            c.access_log = Some(access_log::Config {
                trusted_proxies: vec!["everyone".into()],
                ..Default::default()
            })
        },
        |c| {
            c.backend = Backend::Files {
                directory: PathBuf::new(),
            }
        },
        |c| {
            c.backend = database("A-B");
            owner(c).staging_directory = Some("staging".into());
        },
        // Only a database has a directory beside the served one, and an owner needs it there.
        |c| owner(c).staging_directory = Some("staging".into()),
        |c| c.backend = database("X"),
        |c| owner(c).internal_token_env = "A-B".into(),
    ];
    for (i, change) in generic.into_iter().enumerate() {
        let mut c = owned();
        change(&mut c);
        assert_eq!(refusal(c.validate()), GENERIC, "refused {i}");
    }
    let named: [(Change, &str); 7] = [
        (
            |c| {
                c.metrics = Some(metrics::Config {
                    token_env: String::new(),
                })
            },
            "metrics.token_env must name an environment variable",
        ),
        (
            |c| owner(c).source.as_mut().unwrap().interval_seconds = 59,
            "invalid Master sync policy",
        ),
        (
            |c| owner(c).source.as_mut().unwrap().allow_http = false,
            "invalid Master owner origin",
        ),
        (
            |c| owner(c).local_interval_seconds = Some(300),
            "local interval requires a local-only registry publisher",
        ),
        (
            |c| {
                owner(c).source = None;
                owner(c).local_interval_seconds = Some(59);
            },
            "invalid registry publication interval",
        ),
        (
            |c| {
                owner(c).source = None;
                owner(c).local_interval_seconds = Some(86401);
            },
            "invalid registry publication interval",
        ),
        (
            |c| {
                let mut policy = notification_policy("http://127.0.0.1:9".into());
                policy.interval_seconds = 9;
                c.notify = Some(policy);
            },
            "invalid Master notification configuration",
        ),
    ];
    for (change, text) in named {
        let mut c = owned();
        change(&mut c);
        assert_eq!(refusal(c.validate()), text);
    }
}

#[test]
fn the_interval_of_an_owner_is_that_of_its_source_or_its_own() {
    let owner = |c: Config| c.owner.unwrap().interval_seconds();
    assert_eq!(owner(owned()), 60);
    assert_eq!(owner(local()), 300);
    let mut c = local();
    c.owner.as_mut().unwrap().local_interval_seconds = Some(61);
    assert_eq!(owner(c), 61);
}

/// Retention applies only where synchronization writes snapshots.
#[test]
fn an_owner_prunes_only_what_it_has_synchronized() {
    let directory = tempfile::tempdir().unwrap();
    let keep = |n| Some(Retention { keep_snapshots: n });
    let mut owner = owned().owner.unwrap();
    let build = |owner: &OwnerConfig| {
        Owner::new(Settings {
            policy: owner.clone(),
            scope: registry_scope(),
            directory: directory.path().join("owner"),
            database: None,
            source_token: Some("owner-read".into()),
        })
    };
    let text = "registry owner retention requires a source and keep_snapshots 2..10000";
    owner.retention = keep(2);
    assert!(build(&owner).is_ok());
    owner.retention = keep(1);
    assert_eq!(refusal(build(&owner)), text);
    owner.retention = keep(2);
    owner.source = None;
    owner.local_interval_seconds = Some(300);
    assert_eq!(refusal(build(&owner)), text);
    let parsed: OwnerConfig =
        yaml_serde::from_str("internal_token_env: X\nretention:\n  keep_snapshots: 5\n").unwrap();
    assert_eq!(parsed.retention.unwrap().keep_snapshots, 5);
    assert!(
        yaml_serde::from_str::<OwnerConfig>("internal_token_env: X\nretention:\n  keep: 5\n")
            .is_err()
    );
}

#[test]
fn a_configuration_file_is_bounded_and_names_only_known_keys() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("registry.yaml");
    assert_eq!(refusal(Config::load(&path)), GENERIC);
    let load = |text: String| {
        std::fs::write(&path, text).unwrap();
        Config::load(&path)
    };
    let padded = |length| FILE.to_owned() + &" ".repeat(length - FILE.len());
    let config = load(padded(65536)).unwrap();
    config.validate().unwrap();
    assert!(config.owner.is_none() && config.notify.is_none() && !config.regional_paths);
    for text in [
        padded(65537),
        format!("{FILE}unknown: 1\n"),
        format!("{FILE}owner: {{internal_token_env: X, unknown: 1}}\n"),
        format!("{FILE}notify: {{targets: [], unknown: 1}}\n"),
        FILE.replace("kind: files,", "kind: files, unknown: 1,"),
        FILE.replace("kind: files,", "kind: sqlite,"),
        FILE.replace("region: jp", "region: global"),
    ] {
        assert_ne!(text, FILE);
        assert_eq!(refusal(load(text)), GENERIC);
    }
}

#[test]
fn a_token_for_callers_fits_into_a_header() {
    let c = local();
    for name in [&c.token_env, &c.owner.as_ref().unwrap().internal_token_env] {
        for (token, accepted) in [
            ("!".to_owned(), true),
            ("a".repeat(4096), true),
            ("a".repeat(4097), false),
            ("two words".to_owned(), false),
            ("k\u{e9}y".to_owned(), false),
        ] {
            std::env::set_var(name, token);
            assert_eq!(c.secrets().is_ok(), accepted);
        }
        std::env::remove_var(name);
        let missing = c.secrets().err().unwrap().to_string();
        assert!(missing.ends_with(&format!("variable {name} is not set")));
        std::env::set_var(name, "restored");
    }
}

/// The caller needs all of them to decide which may be the same, whoever they are for.
#[test]
fn every_credential_beside_the_database_password_is_handed_out() {
    let mut c = owned();
    let mut policy = notification_policy("http://127.0.0.1:9".into());
    let mut second = policy.targets[0].clone();
    second.name = "second".into();
    second.token_env = TempEnv::new("SIRIUS_NOTIFY_TEST", "second-admin").keep();
    policy.targets.push(second);
    c.notify = Some(policy);
    let token_env = TempEnv::new("SIRIUS_REGISTRY_METRICS", "registry-metrics").keep();
    c.metrics = Some(metrics::Config { token_env });
    let secrets = c.secrets().unwrap();
    assert_eq!(secrets.token, "registry-read");
    assert_eq!(secrets.internal.as_deref(), Some("registry-admin"));
    assert_eq!(secrets.source.as_deref(), Some("owner-read"));
    assert_eq!(secrets.consumers, ["consumer-admin", "second-admin"]);
    assert_eq!(secrets.metrics.as_deref(), Some("registry-metrics"));

    let secrets = standalone_registry_config("master".into())
        .secrets()
        .unwrap();
    assert_eq!(secrets.token, "owner-read");
    assert!(secrets.internal.is_none() && secrets.source.is_none());
    assert!(secrets.consumers.is_empty() && secrets.metrics.is_none());
}

/// Whoever builds a registry may have forgotten to judge it.
#[tokio::test]
async fn nothing_is_built_from_a_refused_text_or_for_an_owner_without_its_token() {
    let build = |c: &Config, forget: bool| {
        let mut secrets = c.secrets().unwrap();
        if forget {
            secrets.internal = None;
        }
        prepare(c, secrets, program(Gate::tables()))
    };
    let mut c = owned();
    assert_eq!(refusal(build(&c, false)), "");
    assert_eq!(refusal(build(&c, true)), GENERIC);
    // Nor for a configuration with metrics that the program does not collect.
    let token_env = TempEnv::new("SIRIUS_REGISTRY_METRICS", "registry-metrics").keep();
    c.metrics = Some(metrics::Config { token_env });
    assert_eq!(refusal(build(&c, false)), "");
    let nothing = Program {
        scrape: None,
        ..program(Gate::tables())
    };
    assert_eq!(refusal(prepare(&c, c.secrets().unwrap(), nothing)), GENERIC);
    c.scope.region = Region::Cn;
    assert_eq!(refusal(build(&c, false)), GENERIC);
}
