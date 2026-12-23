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

/// What `config` writes while `events` runs. The time stamp of each line is checked and cut out.
fn logged(config: &crate::application_log::Config, events: impl FnOnce()) -> Vec<String> {
    use crate::{access_log::Output, application_log::Config};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("application.log");
    let config = Config {
        output: Output::File {
            path: path.clone(),
            rotation: crate::access_log::Rotation::Never,
            max_files: 1,
        },
        ..config.clone()
    };
    let (subscriber, guard) = config.subscriber().unwrap();
    tracing::subscriber::with_default(subscriber, events);
    drop(guard);
    let text = std::fs::read_to_string(&path).unwrap();
    let lines = text.lines().map(|line| {
        let time = line.split(['"', ' ']).find(|part| part.contains("T"));
        let time = time.unwrap_or_else(|| panic!("no time stamp: {line}"));
        let parsed = chrono::DateTime::parse_from_rfc3339(time).unwrap();
        assert_eq!(parsed.offset().local_minus_utc(), 0, "{line}");
        line.replacen(time, "", 1)
    });
    lines.collect()
}

#[test]
fn application_logging_writes_exactly_these_fields_in_this_form() {
    use crate::{
        access_log::Format,
        application_log::{Config, Level},
    };
    let mut config = Config {
        level: Level::Debug,
        format: Format::Text,
        ..Default::default()
    };
    let events = || {
        tracing::debug!(
            target: "sirius_game::calls",
            attempt = 1_u32,
            bytes = 2_u64,
            cache_hits = 3_u64,
            completed = 4_u64,
            cooldown_ms = 5_u64,
            error_code = "synthetic_failure",
            event = "synthetic",
            failed = 6_u64,
            failover = true,
            job_id = %"job-1",
            listen = ?std::net::Ipv4Addr::LOCALHOST,
            node = "peer-1",
            operation = Some("read"),
            profile = "default",
            region = "jp",
            sdk_code = -7_i64,
            stage = "verify",
            status = 503_u16,
            target = "a1b2",
            total = 8_usize,
            "one {}", "event"
        );
        tracing::error!(
            target: "sirius_game",
            unlisted_text = "must-not-appear",
            unlisted_debug = ?"must-not-appear",
            unlisted_signed = -1_i64,
            unlisted_unsigned = 1_u64,
            unlisted_flag = true,
        );
    };
    let fields = concat!(
        r#"{"attempt":1,"bytes":2,"cache_hits":3,"completed":4,"cooldown_ms":5,"#,
        r#""error_code":"synthetic_failure","event":"synthetic","failed":6,"failover":true,"#,
        r#""job_id":"job-1","listen":"127.0.0.1","message":"one event","node":"peer-1","#,
        r#""operation":"read","profile":"default","region":"jp","sdk_code":-7,"stage":"verify","#,
        r#""status":503,"target":"a1b2","total":8}"#,
    );
    assert_eq!(
        logged(&config, events),
        [
            format!(" DEBUG sirius_game::calls dropped=0 {fields}"),
            " ERROR sirius_game dropped=0 {}".into(),
        ]
    );
    config.format = Format::Json;
    assert_eq!(
        logged(&config, events),
        [
            format!(
                r#"{{"timestamp":"","level":"DEBUG","target":"sirius_game::calls","queue_dropped_records":0,"fields":{fields}}}"#
            ),
            r#"{"timestamp":"","level":"ERROR","target":"sirius_game","queue_dropped_records":0,"fields":{}}"#
                .into(),
        ]
    );
}

#[test]
fn application_logging_reads_only_its_section_and_refuses_it_with_one_text() {
    use crate::{
        access_log::{Format, Output},
        application_log::{Config, Level},
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.yaml");
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        Config::from_file(Some(&path))
    };
    for config in [
        Config::from_file(None),
        read("listen: 127.0.0.1:0\nunknown: [1]\n"),
        read("logging:\n"),
        read("logging: {}\n"),
    ] {
        let config = config.unwrap();
        assert!(matches!(config.level, Level::Info));
        assert!(matches!(config.format, Format::Text));
        assert!(matches!(config.output, Output::Stderr {}));
        assert_eq!(config.queue_capacity, 4096);
    }
    let config = read("logging: {level: warn, format: json, queue_capacity: 65536}\n").unwrap();
    assert!(matches!(config.level, Level::Warn));
    assert!(matches!(config.format, Format::Json));
    assert_eq!(config.queue_capacity, 65536);

    let refused = [
        Config::from_file(Some(&directory.path().join("missing.yaml"))),
        read("logging: [\n"),
        read("logging: info\n"),
        read("logging: {level: verbose}\n"),
        read("logging: {unknown: 1}\n"),
        read("logging: {queue_capacity: 0}\n"),
        read("logging: {output: {type: file, path: /}}\n"),
        read("logging: {output: {type: file, path: log, max_files: 3651}}\n"),
    ];
    let unopened = Config {
        output: Output::File {
            path: path.join("application.log"),
            rotation: Default::default(),
            max_files: 1,
        },
        ..Default::default()
    };
    let refused = refused.into_iter().map(|config| config.err());
    for error in refused.chain([unopened.subscriber().err()]) {
        let error = error.unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "invalid application log configuration");
    }
}
