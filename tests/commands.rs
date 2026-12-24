//! What the commands of the real program print and leave behind when they do their work, and how they
//! refuse work that cannot be done. Usage texts and the two services are in `startup.rs`.
//!
//! No command here needs a network. Git remotes are local repositories.
use serde_json::{json, Value};
use sirius_testkit::{files::write_private, sdk};
use std::{
    path::Path,
    process::{Command, Stdio},
};

const CONFIG: &str = "sirius-api-config.yaml";

struct Finished {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}
impl Finished {
    /// One line on stdout, and nothing on stderr.
    fn line(self) -> String {
        assert_eq!((self.code, self.stderr.as_str()), (Some(0), ""));
        let line = self.stdout.strip_suffix('\n').unwrap();
        assert!(!line.contains('\n'));
        line.into()
    }
    fn json(self) -> Value {
        serde_json::from_str(&self.line()).unwrap()
    }
    /// Status 1, nothing on stdout, and `reason` as the last line of stderr.
    fn refused(self, reason: &str) {
        assert_eq!((self.code, self.stdout.as_str()), (Some(1), ""));
        assert!(
            self.stderr.ends_with(&format!("Error: {reason}\n")),
            "{reason} is not the end of: {}",
            self.stderr
        );
    }
}
fn run(directory: &Path, arguments: &[&str], environment: &[(&str, &str)]) -> Finished {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sirius-api-proxy"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("SIRIUS_") {
            command.env_remove(name);
        }
    }
    let output = command
        .current_dir(directory)
        .args(arguments)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Finished {
        code: output.status.code(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}
/// The smallest region that can be read. Its commands need no token.
fn region(name: &str) -> Value {
    json!({
        "region": name,
        "environment": "release",
        "endpoint": "https://game.example.invalid",
        "client_version": "1.0.3",
        "api_token_env": "SIRIUS_API_TOKEN",
        "internal_token_env": "SIRIUS_INTERNAL_TOKEN",
        "default_cdn_root": "https://cdn.example.invalid",
        "cdn_credential_env": {"https://cdn.example.invalid": "SIRIUS_CDN_CREDENTIAL"},
    })
}
/// JSON is valid YAML and needs no special quoting for Windows paths.
fn configure(directory: &Path, config: &Value) {
    std::fs::write(directory.join(CONFIG), config.to_string()).unwrap();
}

#[test]
fn version_needs_no_configuration() {
    let directory = tempfile::tempdir().unwrap();
    let line = run(directory.path(), &["--version"], &[]).line();
    assert_eq!(
        line,
        concat!("sirius-api-proxy ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn master_import_takes_its_options_from_arguments_and_its_key_from_the_environment() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (manifest, _, table) = sirius_master::fixtures::master_fixture();
    std::fs::create_dir(directory.join("encrypted")).unwrap();
    for (name, bytes) in [
        (
            "MasterManifest.json",
            serde_json::to_vec(&manifest).unwrap(),
        ),
        ("MasterFixture.bin", table.to_vec()),
    ] {
        std::fs::write(directory.join("encrypted").join(name), bytes).unwrap();
    }
    let hex = |bytes: std::ops::Range<u8>| bytes.map(|i| format!("{i:02x}")).collect::<String>();
    let (key, iv) = (hex(0..32), hex(32..64));
    let secrets = [
        ("SIRIUS_MASTER_KEY_HEX", key.as_str()),
        ("SIRIUS_MASTER_IV_HEX", iv.as_str()),
    ];
    let import = |options: &[&str], secrets: &[(&str, &str)]| {
        let arguments = [&["master-import", "encrypted", "output"], options].concat();
        run(directory, &arguments, secrets)
    };

    import(&[], &[]).refused("SIRIUS_MASTER_KEY_HEX is missing");
    import(&[], &secrets[..1]).refused("SIRIUS_MASTER_IV_HEX is missing");
    import(&["--region", "cn"], &secrets).refused("--region must be jp, hk, en or kr");
    for wrong in [
        &["--region"][..],
        &["--region", "en", "--region", "en"],
        &["--region", "en", "--platform", "iOS"],
    ] {
        let refusal = import(wrong, &secrets);
        assert!(refusal.stderr.contains("Error: usage: sirius-api-proxy"));
        assert_eq!(refusal.code, Some(1));
    }
    assert!(!directory.join("output").exists());

    let plain = import(&[], &secrets).json();
    assert_eq!(plain["version"], "fixture-v1");
    // Without the option, as before the program knew regions.
    assert_eq!(plain["region"], "jp");
    assert_eq!(plain.get("resource_version"), None);
    assert!(directory.join("output/CURRENT").is_file());
    let options = ["--resource-version", "r1", "--region", "en"];
    // One directory never holds the snapshots of two regions.
    import(&options, &secrets).refused("invalid Master manifest or JSON");
    std::fs::remove_dir_all(directory.join("output")).unwrap();
    let full = import(&options, &secrets).json();
    assert_eq!(full["region"], "en");
    assert_eq!(full["resource_version"], "r1");
}

#[test]
fn master_git_commands_take_the_configuration_of_the_service_and_the_given_remote() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let (_source, _, master, _) = sirius_master::fixtures::registry_fixture();
    let mut config = region("jp");
    config["platform"] = json!("iOS");
    config["master_directory"] = json!(master);
    // The state directory and the interval are those of the service. The commands ignore them.
    config["master_git"] = json!({"state_directory": "service", "branch": "published"});
    std::fs::write(directory.join("elsewhere.yaml"), config.to_string()).unwrap();
    let place = [("SIRIUS_CONFIG_PATH", "elsewhere.yaml")];

    let commit = run(directory, &["master-git-commit", "first"], &place).json();
    assert_eq!(commit["changed"], true);
    assert_eq!(commit["remote_verified"], false);
    let head = commit["commit"].as_str().unwrap();

    let bare = directory.join("remote.git");
    let bare_path = bare.to_str().unwrap();
    let created = Command::new("git")
        .args(["init", "--bare", "--quiet", bare_path])
        .status();
    assert!(created.unwrap().success());
    let url = url::Url::from_directory_path(&bare).unwrap().to_string();
    // The manual and the smoke test of a release look for this name.
    run(directory, &["master-git-adopt", "empty", &url], &place).refused(
        "NotAdoptable: Master Git remote branch is absent or has no recognizable publication for \
         this scope and layout",
    );
    let push = run(directory, &["master-git-push", "first", &url], &place).json();
    assert_eq!(push["commit"], head);
    assert_eq!(push["remote_verified"], true);
    let published = ["rev-parse", "refs/heads/published"];
    let published = sirius_testkit::git::git_output(&bare, &published).unwrap();
    assert_eq!(published.trim(), head);

    let adoption = run(directory, &["master-git-adopt", "second", &url], &place).json();
    assert_eq!(adoption["commit"], head);
    assert_eq!(adoption["adopted"], true);

    // Without the section the options have defaults. The snapshots have none.
    configure(directory, &region("jp"));
    for arguments in [
        &["master-git-commit", "third"][..],
        &["master-git-push", "third", &url],
    ] {
        run(directory, arguments, &[]).refused("master_directory is required");
    }
    let budget = [("SIRIUS_MASTER_GIT_TIMEOUT_SECONDS", "9")];
    run(directory, &["master-git-adopt", "third", &url], &budget)
        .refused("SIRIUS_MASTER_GIT_TIMEOUT_SECONDS must be an integer from 10 to 600");
    let several = json!({"listen": "127.0.0.1:0", "regions": {"jp": region("jp")}});
    configure(directory, &several);
    run(directory, &["master-git-adopt", "third", &url], &[])
        .refused("Master commands require a single-region configuration");
    for untouched in ["service", "third"] {
        assert!(!directory.join(untouched).exists());
    }
}

#[test]
fn database_commands_read_a_small_file_of_their_own() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    std::fs::write(directory.join("large.yaml"), " ".repeat(65_537)).unwrap();
    std::fs::write(directory.join("wrong.yaml"), "source: master\nother: 1\n").unwrap();
    let missing = std::fs::read(directory.join("missing.yaml")).unwrap_err();
    let missing = format!("the file cannot be read: {missing}");
    let unknown = "unknown setting, expected one of `source`, `scope`, `database`";
    for command in ["master-db-import", "master-db-migrate"] {
        for (file, reason) in [
            ("missing.yaml", missing.as_str()),
            ("large.yaml", "the file is longer than 65536 bytes"),
            ("wrong.yaml", &format!("{unknown} (line 2, column 1)")),
        ] {
            let reason = format!("invalid configuration {file}: {reason}");
            run(directory, &[command, file], &[]).refused(&reason);
        }
    }
}

#[test]
fn asset_dispatch_commands_recover_existing_state_only() {
    const JOB: &str = "6f1d9d6c-0b7e-4f0e-9d0a-3f6b1f0f2a11";
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let command = |name: &str, rest: &[&str]| {
        let arguments = [&[name, "state"], rest].concat();
        run(directory, &arguments, &[])
    };
    let absent = "existing asset dispatch state is required";
    command("asset-dispatch-status", &[]).refused(absent);
    assert!(!directory.join("state").exists());

    let identity = json!({
        "destination_sha256": "a".repeat(64),
        "request": {"region": "jp", "profile": "full", "operation": "update"},
        "profile_revision": "1",
        "environment": "release",
        "platform": "iOS",
        "resource_version": "r1",
        "platform_hash": "h1",
        "require_full_catalog": true,
        "require_full_export": true,
        "require_publication": false,
    });
    let key: sirius_dispatch::outbox::Identity = serde_json::from_value(identity.clone()).unwrap();
    let key = key.key().unwrap();
    let write = |state: Value| {
        let entry = json!({"identity": identity, "state": state});
        let mut ledger = json!({"schema_version": 1, "entries": {}});
        ledger["entries"][&key] = entry;
        std::fs::create_dir_all(directory.join("state")).unwrap();
        std::fs::write(directory.join("state/outbox.json"), ledger.to_string()).unwrap();
    };
    write(json!({"state": "failed", "job_id": null, "code": "submission_ambiguous"}));
    let status = command("asset-dispatch-status", &[]).json();
    assert_eq!(status[&key]["state"]["code"], "submission_ambiguous");
    let submitted = json!({"state": "submitted", "job_id": JOB});
    let adopted = command("asset-dispatch-adopt", &[&key, JOB]).json();
    assert_eq!(adopted["state"], submitted);
    let entry = command("asset-dispatch-entry", &[&key]).json();
    assert_eq!(entry, adopted);
    command("asset-dispatch-archive", &[&key, JOB])
        .refused("invalid asset dispatch identity or transition");

    write(json!({
        "state": "completed",
        "job_id": JOB,
        "catalog_sha256": "b".repeat(64),
        "publication_id": null,
    }));
    let archived = command("asset-dispatch-archive", &[&key, JOB]).json();
    assert_eq!(archived["state"]["state"], "completed");
    assert_eq!(command("asset-dispatch-status", &[]).line(), "{}");
    let entry = command("asset-dispatch-entry", &[&key]).json();
    assert_eq!(entry, archived);
    let unknown = format!("sirius-{}", "0".repeat(64));
    let entry = command("asset-dispatch-entry", &[&unknown]).line();
    assert_eq!(entry, "null");
}

#[test]
fn global_account_bootstrap_only_plans_by_default() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(directory, private).unwrap();
    }
    write_private(&directory.join("device.json"), &sdk::device());
    let arguments = [
        "global-account",
        "bootstrap",
        "--client-version",
        "1.0.3",
        "--identity",
        "identity.json",
        "--device",
        "device.json",
    ];
    let plan = run(directory, &arguments, &[]).json();
    assert_eq!(plan["mode"], "offline-plan");
    assert_eq!(plan["network_requests"], 0);
    assert!(!directory.join("identity.json").exists());

    // An option of the other command, a repeated one, and one without its value.
    for wrong in [
        &["--account", "guest"][..],
        &["--show-player-id"],
        &["--device", "device.json"],
        &["--sdk-origin"],
    ] {
        let refusal = run(directory, &[&arguments, wrong].concat(), &[]);
        assert!(refusal.stderr.contains("Error: usage: sirius-api-proxy"));
        assert_eq!(refusal.code, Some(1));
    }
}

#[test]
fn global_account_verify_finds_its_region() {
    let directory = tempfile::tempdir().unwrap();
    let directory = directory.path();
    let verify = |region: &[&str]| {
        let arguments = ["global-account", "verify", "--account", "guest"];
        run(directory, &[&arguments, region].concat(), &[])
    };
    configure(directory, &region("hk"));
    verify(&["--region", "en"]).refused("--region does not match the configuration");
    let several = json!({
        "listen": "127.0.0.1:0",
        "regions": {"hk": region("hk"), "jp": region("jp")},
    });
    configure(directory, &several);
    verify(&[]).refused("--region is required for a multi-region configuration");
    verify(&["--region", "en"]).refused("the region is not configured");
    verify(&["--region", "zz"]).refused("--region must be hk, en or kr");
    // The region is found, but its accounts do not log in through the SDK.
    let mut jp = region("jp");
    jp["protocol_directory"] = json!(sirius_testkit::paths::protocol_directory("jp"));
    configure(directory, &jp);
    for selection in [&[][..], &["--region", "jp"]] {
        verify(selection)
            .refused("operation is not supported by the verified protocol for this region");
    }
}
