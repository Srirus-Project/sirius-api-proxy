//! The configuration file, its section `owner` and the credentials that it names.

use super::support::{
    notification_policy, program, registry_owner_config, standalone_registry_config,
};
use crate::{
    owner::{Owner, Settings},
    prepare, Backend, Config, OwnerConfig, Program, Secrets,
};
use sirius_core::{error::AppError, problems::ConfigProblem, region::Region};
use sirius_http::{access_log, listener::TlsConfig, metrics};
use sirius_internal::capability::Capability;
use sirius_master::{admission::Gate, fixtures::registry_scope, retention::Retention};
use sirius_testkit::env::TempEnv;
use std::path::PathBuf;

/// The settings that are refused, one after the other.
fn refused<T>(result: Result<T, impl Into<AppError>>) -> String {
    match result.err().map(Into::into) {
        Some(AppError::Settings(problems)) => {
            let paths: Vec<_> = problems.iter().map(ConfigProblem::path).collect();
            paths.join(" ")
        }
        Some(other) => panic!("{other}"),
        None => String::new(),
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
        assert_eq!(refused(c.validate()), "", "accepted {i}");
    }
    let refusals: [(&str, Change); 24] = [
        ("internal_listen", |c| {
            c.listen = "0.0.0.0:9".parse().unwrap();
            c.internal_listen = Some("127.0.0.1:9".parse().unwrap());
        }),
        ("scope.region", |c| c.scope.region = Region::Cn),
        ("scope.environment", |c| c.scope.environment = String::new()),
        ("scope.environment", |c| {
            c.scope.environment = "a".repeat(257)
        }),
        ("scope.environment", |c| c.scope.environment = "a/b".into()),
        ("token_env", |c| c.token_env = String::new()),
        ("token_env", |c| c.token_env = "A".repeat(129)),
        ("token_env", |c| c.token_env = "A-B".into()),
        ("logging.queue_capacity", |c| {
            c.logging = Some(sirius_telemetry::Config {
                queue_capacity: 0,
                ..Default::default()
            })
        }),
        ("tls.private_key_file", |c| {
            c.tls = Some(TlsConfig {
                certificate_file: "certificate.pem".into(),
                private_key_file: PathBuf::new(),
                handshake_timeout_ms: 10_000,
            })
        }),
        ("access_log.trusted_proxies[0]", |c| {
            c.access_log = Some(access_log::Config {
                trusted_proxies: vec!["everyone".into()],
                ..Default::default()
            })
        }),
        ("backend.directory", |c| {
            c.backend = Backend::Files {
                directory: PathBuf::new(),
            }
        }),
        ("backend.connection.password_env", |c| {
            c.backend = database("A-B");
            owner(c).staging_directory = Some("staging".into());
        }),
        // Only a database has a directory beside the served one, and an owner needs it there.
        ("owner.staging_directory", |c| {
            owner(c).staging_directory = Some("staging".into())
        }),
        ("owner.staging_directory", |c| c.backend = database("X")),
        ("owner.internal_token_env", |c| {
            owner(c).internal_token_env = "A-B".into()
        }),
        ("owner.internal_token_envs.master_notify", |c| {
            owner(c).internal_token_envs.master_notify = Some(String::new())
        }),
        ("metrics.token_env", |c| {
            c.metrics = Some(metrics::Config {
                token_env: String::new(),
            })
        }),
        ("owner.source.interval_seconds", |c| {
            owner(c).source.as_mut().unwrap().interval_seconds = 59
        }),
        ("owner.source.origin", |c| {
            owner(c).source.as_mut().unwrap().allow_http = false
        }),
        ("owner.local_interval_seconds", |c| {
            owner(c).local_interval_seconds = Some(300)
        }),
        ("owner.local_interval_seconds", |c| {
            owner(c).source = None;
            owner(c).local_interval_seconds = Some(59);
        }),
        ("owner.local_interval_seconds", |c| {
            owner(c).source = None;
            owner(c).local_interval_seconds = Some(86401);
        }),
        ("notify.interval_seconds", |c| {
            let mut policy = notification_policy("http://127.0.0.1:9".into());
            policy.interval_seconds = 9;
            c.notify = Some(policy);
        }),
    ];
    let mut every = owned();
    for (path, change) in refusals {
        let mut c = owned();
        change(&mut c);
        assert_eq!(refused(c.validate()), path);
        change(&mut every);
    }
    // All mistakes are told at once, in the order of the checks and each once. The region without a
    // Master concerns the notifications, too.
    let expected = "internal_listen scope.region scope.environment token_env logging.queue_capacity \
                    tls.private_key_file access_log.trusted_proxies[0] metrics.token_env \
                    backend.connection.password_env owner.internal_token_env \
                    owner.internal_token_envs.master_notify owner.staging_directory owner.local_interval_seconds notify notify.interval_seconds";
    every.backend = database("A-B");
    owner(&mut every).staging_directory = None;
    assert_eq!(refused(every.validate()), expected);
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
    owner.retention = keep(2);
    assert!(build(&owner).is_ok());
    owner.retention = keep(1);
    assert_eq!(refused(build(&owner)), "retention.keep_snapshots");
    owner.retention = keep(2);
    owner.source = None;
    owner.local_interval_seconds = Some(300);
    assert_eq!(refused(build(&owner)), "retention");
    let parsed: OwnerConfig =
        yaml_serde::from_str("internal_token_env: X\nretention:\n  keep_snapshots: 5\n").unwrap();
    assert_eq!(parsed.retention.unwrap().keep_snapshots, 5);
    assert!(
        yaml_serde::from_str::<OwnerConfig>("internal_token_env: X\nretention:\n  keep: 5\n")
            .is_err()
    );
}

#[test]
fn a_token_for_callers_fits_into_a_header() {
    let mut c = local();
    let narrow = &mut c.owner.as_mut().unwrap().internal_token_envs;
    let notify = TempEnv::new("SIRIUS_REGISTRY_NOTIFY", "registry-notify").keep();
    narrow.master_notify = Some(notify.clone());
    let admin = &c.owner.as_ref().unwrap().internal_token_env;
    for (setting, name) in [
        ("token_env", &c.token_env),
        ("owner.internal_token_env", admin),
        ("owner.internal_token_envs.master_notify", &notify),
    ] {
        for (token, accepted) in [
            ("!".to_owned(), true),
            ("a".repeat(4096), true),
            ("a".repeat(4097), false),
            ("two words".to_owned(), false),
            ("k\u{e9}y".to_owned(), false),
        ] {
            std::env::set_var(name, token);
            let expected = if accepted { "" } else { setting };
            assert_eq!(refused(c.secrets()), expected);
        }
        std::env::remove_var(name);
        let missing = c.secrets().err().unwrap().to_string();
        let expected = format!("{setting}: environment variable {name} is not set");
        assert_eq!(missing, expected);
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
    let internal = |secrets: &Secrets| {
        let tokens = secrets.internal.as_ref().unwrap();
        let tokens = tokens.opening(Capability::MasterNotify);
        tokens.map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(internal(&c.secrets().unwrap()), ["registry-admin"]);
    let notify = TempEnv::new("SIRIUS_REGISTRY_NOTIFY", "registry-notify").keep();
    c.owner.as_mut().unwrap().internal_token_envs.master_notify = Some(notify);
    let secrets = c.secrets().unwrap();
    assert_eq!(secrets.token, "registry-read");
    assert_eq!(secrets.internal.as_ref().unwrap().full(), "registry-admin");
    assert_eq!(internal(&secrets), ["registry-admin", "registry-notify"]);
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
    let generic = |error| matches!(error, Some(AppError::Config(_)));
    let mut c = owned();
    assert!(build(&c, false).is_ok());
    assert!(generic(build(&c, true).err()));
    // Nor for a configuration with metrics that the program does not collect.
    let token_env = TempEnv::new("SIRIUS_REGISTRY_METRICS", "registry-metrics").keep();
    c.metrics = Some(metrics::Config { token_env });
    assert!(build(&c, false).is_ok());
    let nothing = Program {
        scrape: None,
        ..program(Gate::tables())
    };
    assert!(generic(prepare(&c, c.secrets().unwrap(), nothing).err()));
    c.scope.region = Region::Cn;
    assert_eq!(refused(build(&c, false)), "scope.region");
}
