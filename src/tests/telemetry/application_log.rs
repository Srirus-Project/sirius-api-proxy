//! Levels, fields, targets and outputs of the application log.

#[test]
fn application_logging_filters_levels_fields_and_dependency_targets_and_flushes_on_drop() {
    use crate::{
        access_log::{Format, Output, Rotation},
        application_log,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    for _ in 0..2 {
        let config = application_log::Config {
            level: application_log::Level::Info,
            format: Format::Json,
            output: Output::File {
                path: path.clone(),
                rotation: Rotation::Never,
                max_files: 7,
            },
            queue_capacity: 128,
        };
        let (subscriber, guard) = config.subscriber().unwrap();
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!("debug-must-not-appear");
            tracing::info!(target: "reqwest::connect", "dependency-secret-must-not-appear");
            tracing::info!(
                authorization = "credential-must-not-appear",
                body = "body-must-not-appear",
                completed = 7_u64,
                stage = "verify\nforged-line",
                "safe application event"
            );
            tracing::warn!(error_code = "synthetic_failure", "safe failure event");
        });
        drop(guard);
    }
    let text = std::fs::read_to_string(&path).unwrap();
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["fields"]["completed"].as_u64(), Some(7));
    assert_eq!(
        rows[0]["fields"]["stage"].as_str(),
        Some("verify\nforged-line")
    );
    assert_eq!(rows[1]["level"].as_str(), Some("WARN"));
    assert!(!text.contains("must-not-appear"));
    assert!(!text.contains("\nforged-line"));
    assert!(rows
        .iter()
        .all(|row| row["queue_dropped_records"].as_u64() == Some(0)));
}

#[test]
fn application_logging_off_text_bounds_and_invalid_output_are_enforced() {
    use crate::{
        access_log::{Format, Output, Rotation},
        application_log,
    };
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("events.log");
    let mut config = application_log::Config {
        level: application_log::Level::Off,
        format: Format::Text,
        output: Output::File {
            path: path.clone(),
            rotation: Rotation::Never,
            max_files: 3,
        },
        queue_capacity: 32,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::error!("off-must-not-appear");
    });
    drop(guard);
    assert!(std::fs::read_to_string(&path).unwrap().is_empty());
    config.level = application_log::Level::Trace;
    let (subscriber, guard) = config.subscriber().unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::trace!(stage = "雪".repeat(2000), "bounded application event");
    });
    drop(guard);
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1);
    assert!(text.contains("TRACE"));
    assert!(text.len() < 1400);
    config.queue_capacity = 0;
    assert!(config.validate().is_err());
    config.queue_capacity = 32;
    let blocked = root.path().join("blocked");
    std::fs::write(&blocked, b"not a directory").unwrap();
    config.output = Output::File {
        path: blocked.join("must-not-appear.log"),
        rotation: Rotation::Never,
        max_files: 3,
    };
    let error = config.subscriber().err().unwrap().to_string();
    assert!(!error.contains("must-not-appear"));
    for yaml in [
        "level: verbose",
        "queue_capacity: 65537",
        "output: {type: stderr, path: ignored}",
        "output: {type: file, path: log, max_files: 0}",
    ] {
        assert!(!yaml_serde::from_str::<application_log::Config>(yaml)
            .is_ok_and(|c| c.validate().is_ok()));
    }
}

/// Writes two events for each target, one of a crate root and one of a module, and returns the names.
macro_rules! log_events {
    ($($name:literal),* $(,)?) => {{
        $(
            tracing::info!(target: $name, "root event");
            tracing::info!(target: concat!($name, "::module"), "module event");
        )*
        [$($name),*]
    }};
}

#[test]
fn application_logging_accepts_exactly_the_crates_of_the_workspace() {
    use crate::{
        access_log::{Format, Output, Rotation},
        application_log,
    };
    let manifest: toml_edit::DocumentMut = include_str!("../../../Cargo.toml").parse().unwrap();
    let members = manifest["workspace"]["members"].as_array().unwrap();
    let mut program: Vec<_> = members
        .iter()
        .map(|path| path.as_str().unwrap().strip_prefix("crates/").unwrap())
        // Only dev-dependencies, so it cannot log in the program.
        .filter(|name| *name != "sirius-testkit")
        .chain([manifest["package"]["name"].as_str().unwrap()])
        .map(|name| name.replace('-', "_"))
        .collect();
    program.sort();

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    let config = application_log::Config {
        level: application_log::Level::Trace,
        format: Format::Json,
        output: Output::File {
            path: path.clone(),
            rotation: Rotation::Never,
            max_files: 1,
        },
        queue_capacity: 128,
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    let (written, _) = tracing::subscriber::with_default(subscriber, || {
        let written = log_events![
            "sirius_api",
            "sirius_api_proxy",
            "sirius_cache",
            "sirius_client_auth",
            "sirius_core",
            "sirius_dispatch",
            "sirius_game",
            "sirius_global_sdk",
            "sirius_http",
            "sirius_internal",
            "sirius_master",
            "sirius_master_db",
            "sirius_master_git",
            "sirius_master_http",
            "sirius_master_pipeline",
            "sirius_net",
            "sirius_postgres",
            "sirius_protocol",
            "sirius_registry",
            "sirius_routing",
            "sirius_telemetry",
        ];
        let refused = log_events![
            "",
            "hyper",
            "reqwest",
            "sirius",
            "sirius_api_proxy_extra",
            "sirius_ap",
            "sirius_testkit",
            "sqlx",
        ];
        (written, refused)
    });
    drop(guard);

    assert_eq!(program, written);
    assert_eq!(program, application_log::CRATES);
    let expected: Vec<_> = written
        .iter()
        .flat_map(|name| [name.to_string(), format!("{name}::module")])
        .collect();
    let targets: Vec<_> = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .map(|row| row["target"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(targets, expected);
}
