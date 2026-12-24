//! What an operator reads about a file that is no configuration.

use super::contracts::documents;
use crate::config::{
    credentials::refs::{of_deployment, of_registry},
    read_import, read_logging, read_registry, DeploymentConfig,
};
use serde_json::Value;
use sirius_telemetry::{
    sink::{Format, Output},
    Level,
};
use sirius_testkit::{env::TempEnv, files::lf};
use std::{collections::BTreeSet, path::Path};

/// Stands for a secret in a place where the name of its variable belongs.
const PASTED: &str = "pasted-S3cret!";
const REGISTRY: &str = "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: Android}\nbackend: {kind: files, directory: m}\n";

/// What is said about the text of a service.
fn refusal(text: &str) -> String {
    let refused = DeploymentConfig::parse(text).err();
    refused.expect("accepted").to_string()
}
fn example() -> String {
    lf(include_str!(
        "../../../sirius-multi-region-config.example.yaml"
    ))
}

#[test]
fn every_kind_of_mistake_in_a_file_reads_differently() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("registry.yaml");
    let refusal = |text: Option<&str>| {
        if let Some(text) = text {
            std::fs::write(&path, text).unwrap();
        }
        let refused = read_registry(&path).err().unwrap().to_string();
        let file = format!("invalid configuration {}: ", path.display());
        refused.strip_prefix(&file).unwrap().to_owned()
    };
    let missing = refusal(None);
    assert!(
        missing.starts_with("the file cannot be read: "),
        "{missing}"
    );
    let broken = refusal(Some(&format!("{REGISTRY}notify: [{PASTED}\n")));
    assert!(
        broken.starts_with("the file is not valid YAML: ") && broken.contains("line "),
        "{broken}"
    );
    let unknown = refusal(Some(&format!("{REGISTRY}notify:\n  {PASTED}: 1\n")));
    assert!(
        unknown.starts_with("notify: unknown setting, expected one of `") && unknown.contains("6"),
        "{unknown}"
    );
    let wrong = REGISTRY.replace("127.0.0.1:0", PASTED);
    assert_eq!(
        refusal(Some(&wrong)),
        "listen: invalid socket address syntax (line 1, column 9)"
    );
    let empty = REGISTRY.replace("token_env: X", "token_env: ''");
    let empty = refusal(Some(&empty));
    assert!(empty.starts_with("token_env: must name"), "{empty}");
    for text in [missing, broken, unknown, empty] {
        assert!(!text.contains(PASTED), "{text}");
    }
}

#[test]
fn a_wrong_type_in_a_file_of_several_regions_has_its_line_and_setting() {
    let text = example();
    let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
    let hk = lines.iter().position(|line| line == "  hk:").unwrap();
    let own = lines[hk..].iter().position(|l| l.contains("session_lock"));
    let line = hk + own.unwrap();
    lines[line] = format!("    session_lock: {PASTED}");
    let place = format!("(line {}, column 19)", line + 1);
    let expected = format!("regions.hk.session_lock: found string, expected a boolean {place}");
    assert_eq!(refusal(&lines.join("\n")), expected);
    // The parts of a section with variants have no places of their own.
    lines[line] = format!("    response_cache: {{backend: memory, ttl_ms: {PASTED}}}");
    let place = format!("(in the section at line {}, column 5)", hk + 2);
    let expected = format!("regions.hk.response_cache: found string, expected u64 {place}");
    assert_eq!(refusal(&lines.join("\n")), expected);
    lines[line] = "    response_cache: 7".into();
    let place = format!("(line {}, column 21)", line + 1);
    let other = refusal(&lines.join("\n"));
    let start = "regions.hk.response_cache: found integer, expected ";
    assert!(
        other.starts_with(start) && other.ends_with(&place),
        "{other}"
    );
    let unknown = refusal(&text.replace("regions:\n", "unknown: 1\nregions:\n"));
    assert!(unknown.starts_with("unknown setting, "), "{unknown}");
}

/// The second reading knows no numbers where a text is wanted. It must not change the answer.
#[test]
fn a_number_in_place_of_a_text_stays_refused_although_it_has_no_line() {
    let single = lf(include_str!("../../../sirius-api-config.example.yaml"));
    let text = single.replace("environment: release", "environment: 2026");
    assert_ne!(text, single);
    yaml_serde::from_str::<crate::config::Config>(&text).unwrap();
    assert_eq!(refusal(&text), "found integer, expected a string");
}

#[test]
fn every_mistake_in_the_settings_is_told_at_once_with_its_path() {
    let mut value: Value = yaml_serde::from_str(&example()).unwrap();
    value["regions"]["jp"]["upstream"]["timeout_ms"] = 1.into();
    value["regions"]["jp"]["environment"] = PASTED.into();
    value["regions"]["hk"]["endpoint"] = format!("http://{PASTED}").into();
    value["regions"]["hk"]["peer_token_env"] = value["regions"]["hk"]["api_token_env"].clone();
    value["regions"]["kr"]["tls"] = serde_json::json!({
        "certificate_file": "", "private_key_file": "key.pem"
    });
    let text = value.to_string();
    let expected = "\
regions.hk.peer_token_env: must name a variable of its own
regions.hk.endpoint: must be an HTTPS origin
regions.jp.upstream.timeout_ms: must be 100 to 300000
regions.jp.environment: must have letters, digits and hyphens only
regions.kr.tls: belongs at the root of the file
regions.kr.tls.certificate_file: must not be empty";
    assert_eq!(refusal(&text), expected);
    assert_eq!(refusal(&text), expected, "always in the same order");
}

/// Whatever stands in a file, an error repeats only what belongs to this program.
#[test]
fn no_text_of_a_file_comes_back_in_an_error() {
    fn change(value: &Value, changed: &mut Vec<Value>, wrap: &dyn Fn(Value) -> Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    let with = |key: &str, value: Value| {
                        let mut fields = fields.clone();
                        fields.insert(key.into(), value);
                        wrap(fields.into())
                    };
                    change(value, changed, &|value| with(key, value));
                }
                let mut fields = fields.clone();
                fields.insert(PASTED.into(), PASTED.into());
                changed.push(wrap(fields.into()));
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    let with = |value: Value| {
                        let mut items = items.clone();
                        items[index] = value;
                        wrap(items.into())
                    };
                    change(item, changed, &with);
                }
            }
            _ => changed.push(wrap(PASTED.into())),
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("registry.yaml");
    let api = |text: &str| DeploymentConfig::parse(text).err().map(|e| e.to_string());
    let registry = |text: &str| {
        std::fs::write(&path, text).unwrap();
        read_registry(&path).err().map(|e| e.to_string())
    };
    let mut refused = 0;
    for (file, read) in [
        ("config/api.yaml", &api as &dyn Fn(&str) -> Option<String>),
        ("config/registry.yaml", &registry),
    ] {
        for text in documents(file) {
            let document: Value = yaml_serde::from_str(&text).unwrap();
            let mut changed = Vec::new();
            change(&document, &mut changed, &|value| value);
            for document in changed {
                // As YAML has it, so that the lines and the quotes are those of a file.
                let text = yaml_serde::to_string(&document).unwrap();
                if let Some(error) = read(&text) {
                    assert!(!error.contains(PASTED), "{error}");
                    refused += 1;
                }
            }
        }
    }
    assert!(refused > 300, "{refused}");
}

#[test]
fn the_shipped_examples_have_no_problems() {
    for text in [
        include_str!("../../../sirius-api-config.example.yaml"),
        include_str!("../../../sirius-multi-region-config.example.yaml"),
        include_str!("../../../docs/examples/en.yaml"),
        include_str!("../../../docs/examples/hk.yaml"),
        include_str!("../../../docs/examples/kr.yaml"),
        include_str!("../../../docs/examples/master-publisher.yaml"),
    ] {
        DeploymentConfig::parse(text).map(drop).unwrap();
    }
    let registry = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/docs/examples/master-registry.yaml"
    );
    read_registry(Path::new(registry)).map(drop).unwrap();
}

/// The rules about credentials only see what is on the list. The documents have every key, so one that
/// is new and forgotten there fails here.
#[test]
fn every_variable_of_a_configuration_is_on_the_list_of_credentials() {
    fn named(value: &Value, path: &str, found: &mut BTreeSet<(String, String)>) {
        let entries: Vec<(String, &Value)> = match value {
            Value::Object(fields) => {
                let dot = if path.is_empty() { "" } else { "." };
                let entries = fields.iter();
                entries
                    .map(|(key, value)| (format!("{path}{dot}{key}"), value))
                    .collect()
            }
            Value::Array(items) => {
                let entries = items.iter().enumerate();
                entries
                    .map(|(index, item)| (format!("{path}[{index}]"), item))
                    .collect()
            }
            _ => return,
        };
        // Its keys say what a token is for.
        let variables = path.ends_with("internal_token_envs");
        for (path, value) in entries {
            if path.ends_with("cdn_credential_env") {
                let variables = value.as_object().unwrap().values();
                let variables = variables.map(|v| v.as_str().unwrap().to_owned());
                found.extend(variables.map(|variable| (path.clone(), variable)));
            } else if variables || path.ends_with("_env") {
                found.extend(value.as_str().map(|v| (path.clone(), v.to_owned())));
            } else {
                named(value, &path, found);
            }
        }
    }
    let written = |text: &str| {
        let mut found = BTreeSet::new();
        named(&yaml_serde::from_str(text).unwrap(), "", &mut found);
        assert!(!found.is_empty());
        found
    };
    for text in documents("config/api.yaml") {
        let config: DeploymentConfig = match text.contains("\nregions:\n") {
            true => DeploymentConfig::Multi(yaml_serde::from_str(&text).unwrap()),
            false => DeploymentConfig::Single(yaml_serde::from_str(&text).unwrap()),
        };
        let listed = of_deployment(&config.regions(), config.process().metrics);
        let listed = listed.into_iter().map(|r| (r.path, r.variable));
        assert_eq!(listed.collect::<BTreeSet<_>>(), written(&text));
    }
    for text in documents("config/registry.yaml") {
        let listed = of_registry(&yaml_serde::from_str(&text).unwrap()).into_iter();
        let listed = listed.map(|r| (r.path, r.variable));
        assert_eq!(listed.collect::<BTreeSet<_>>(), written(&text));
    }
}

#[test]
fn application_logging_reads_only_its_section_and_names_what_it_refuses() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.yaml");
    let read = |text: &str| {
        std::fs::write(&path, text).unwrap();
        read_logging(&path)
    };
    for text in [
        "listen: 127.0.0.1:0\nunknown: [1]\n",
        "logging:\n",
        "logging: {}\n",
    ] {
        let config = read(text).unwrap();
        assert!(matches!(config.level, Level::Info));
        assert!(matches!(config.format, Format::Text));
        assert!(matches!(config.output, Output::Stderr {}));
        assert_eq!(config.queue_capacity, 4096);
    }
    let config = read("logging: {level: warn, format: json, queue_capacity: 65536}\n").unwrap();
    assert!(matches!(config.level, Level::Warn));
    assert!(matches!(config.format, Format::Json));
    assert_eq!(config.queue_capacity, 65536);

    let file = format!("invalid configuration {}: ", path.display());
    for (text, expected) in [
        ("listen: 1\nlogging: [\n", "the file is not valid YAML: "),
        ("logging: info\n", "logging: found string, expected "),
        (
            "listen: 1\nlogging: {level: verbose}\n",
            "logging.level: unknown value, expected one of ",
        ),
        ("logging: {unknown: 1}\n", "logging: unknown setting, "),
        (
            "logging: {queue_capacity: 0}\n",
            "logging.queue_capacity: the queue of a log holds 1 to 65536 records",
        ),
        (
            "logging: {output: {type: file, path: /}}\n",
            "logging.output.path: the path of a log ends in a file name",
        ),
        (
            "logging: {output: {type: file, path: log, max_files: 3651}}\n",
            "logging.output.max_files: a log keeps 1 to 3650 files",
        ),
    ] {
        let error = read(text).err().unwrap().to_string();
        let error = error.strip_prefix(&file).unwrap();
        assert!(error.starts_with(expected), "{error}");
        let located = error.contains("(line ") || error.contains(" at line ");
        assert_eq!(located, !expected.contains("log "), "{error}");
    }
    let missing = read_logging(&directory.path().join("missing.yaml")).err();
    let missing = missing.unwrap().to_string();
    assert!(missing.contains("the file cannot be read"), "{missing}");
}

#[test]
fn a_configuration_file_is_bounded_and_names_only_known_keys() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("registry.yaml");
    assert!(read_registry(&path).is_err());
    let load = |text: String| {
        std::fs::write(&path, text).unwrap();
        read_registry(&path)
    };
    let padded = |length| REGISTRY.to_owned() + &" ".repeat(length - REGISTRY.len());
    let config = load(padded(65536)).unwrap();
    assert!(config.owner.is_none() && config.notify.is_none() && !config.regional_paths);
    for (text, expected) in [
        (padded(65537), "the file is longer than 65536 bytes"),
        (" ".repeat(65537), "the file is longer than 65536 bytes"),
        (format!("{REGISTRY}unknown: 1\n"), "unknown setting, "),
        (
            format!("{REGISTRY}owner: {{internal_token_env: X, unknown: 1}}\n"),
            "owner: unknown setting, ",
        ),
        (
            format!("{REGISTRY}notify: {{targets: [], unknown: 1}}\n"),
            "notify: unknown setting, ",
        ),
        (
            REGISTRY.replace("kind: files,", "kind: files, unknown: 1,"),
            "backend: unknown setting, ",
        ),
        (
            REGISTRY.replace("kind: files,", "kind: sqlite,"),
            "backend.kind: unknown value, expected `files` or `postgres`",
        ),
        (
            REGISTRY.replace("region: jp", "region: global"),
            "scope: unknown value, ",
        ),
    ] {
        assert_ne!(text, REGISTRY);
        let error = load(text).err().unwrap().to_string();
        assert!(error.contains(&format!(": {expected}")), "{error}");
    }
}

/// The commands for a database have a file of their own and need its password at once.
#[test]
fn the_file_of_a_database_command_is_judged_with_its_password() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("database.yaml");
    let text = "source: master\nscope: {region: jp, environment: release, platform: iOS}\ndatabase:\n  host: 127.0.0.1\n  port: 0\n  database: master\n  username: ''\n  password_env: SIRIUS_LOAD_TEST_UNSET\n  plaintext_loopback: true\n";
    std::fs::write(&path, text).unwrap();
    let error = read_import(&path).err().unwrap().to_string();
    let lines: Vec<_> = error.lines().skip(1).collect();
    let paths: Vec<_> = lines
        .iter()
        .map(|l| l.split(": ").next().unwrap())
        .collect();
    assert_eq!(
        paths,
        [
            "database.port",
            "database.username",
            "database.password_env"
        ]
    );
    let unset = "environment variable SIRIUS_LOAD_TEST_UNSET is not set";
    assert!(lines[2].ends_with(unset), "{error}");
    // No header has the password, so any text is one.
    let password = TempEnv::new("SIRIUS_LOAD_TEST", "p\u{e4}ss\nword");
    let text = text.replace("port: 0", "port: 1").replace("''", "writer");
    let text = text.replace("SIRIUS_LOAD_TEST_UNSET", password.name());
    std::fs::write(&path, text).unwrap();
    assert!(read_import(&path).is_ok());
}
