//! Starts the real program the way an operator does: arguments, environment and files go in,
//! exit status, output and sockets come out. The order of logging, parsing, binding and
//! starting workers is visible only here. The release smoke scripts cover `--version`, the
//! API routes with their token matrix, and the reserved CN region.
//!
//! Every wait has a hard limit and every child is killed when its handle is dropped. Only
//! loopback addresses and temporary directories are used.
use serde_json::{json, Value};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::Path,
    process::{ExitStatus, Stdio},
    time::Duration,
};
#[cfg(unix)]
use tokio::io::AsyncWriteExt;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines},
    process::{Child, ChildStderr, Command},
};

/// Generous for a slow CI runner; a healthy step takes well under a second.
const LIMIT: Duration = Duration::from_secs(60);
const ANY_PORT: (Ipv4Addr, u16) = (Ipv4Addr::LOCALHOST, 0);
const LISTENING: &str = "listening";
/// Placeholder values for every variable the configurations below refer to.
const SECRETS: &[(&str, &str)] = &[
    ("SIRIUS_HK_API_TOKEN", "hk-public"),
    ("SIRIUS_HK_INTERNAL_TOKEN", "hk-internal"),
    ("SIRIUS_HK_PEER_TOKEN", "hk-peer"),
    ("SIRIUS_EN_API_TOKEN", "en-public"),
    ("SIRIUS_EN_INTERNAL_TOKEN", "en-internal"),
    ("SIRIUS_EN_PEER_TOKEN", "en-peer"),
    ("SIRIUS_REGISTRY_TOKEN", "registry-public"),
    ("SIRIUS_REGISTRY_INTERNAL_TOKEN", "registry-internal"),
    ("SIRIUS_MASTER_OWNER_TOKEN", "owner-public"),
    ("SIRIUS_MASTER_KEY_HEX", ZERO_KEY),
    ("SIRIUS_MASTER_IV_HEX", ZERO_KEY),
];
const ZERO_KEY: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Stands for a credential that must not come back in any output.
const REUSED: &str = "one-reused-credential";

async fn limited<T>(step: &str, work: impl Future<Output = T>) -> T {
    match tokio::time::timeout(LIMIT, work).await {
        Ok(value) => value,
        Err(_) => panic!("{step}: not finished after {LIMIT:?}"),
    }
}

/// One run of the program.
struct Program {
    child: Child,
    errors: Lines<BufReader<ChildStderr>>,
    stderr: String,
}
struct Finished {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}
impl Program {
    fn spawn(directory: &Path, arguments: &[&str], environment: &[(&str, &str)]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sirius-api-proxy"));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SIRIUS_") {
                command.env_remove(name);
            }
        }
        let mut child = command
            .current_dir(directory)
            .args(arguments)
            .envs(SECRETS.iter().chain(environment).copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let errors = BufReader::new(child.stderr.take().unwrap()).lines();
        Self {
            child,
            errors,
            stderr: String::new(),
        }
    }
    async fn next_line(&mut self) -> Option<String> {
        let line = self.errors.next_line().await.unwrap()?;
        // Captured by the test harness and shown only when the test fails.
        eprintln!("{line}");
        self.stderr.push_str(&line);
        self.stderr.push('\n');
        Some(line)
    }
    /// Whether the program reports its listener; false once it closed its error output.
    async fn listens(&mut self) -> bool {
        limited("start", async {
            while let Some(line) = self.next_line().await {
                if line.contains(LISTENING) {
                    return true;
                }
            }
            false
        })
        .await
    }
    #[cfg(unix)]
    async fn terminate(&self) {
        let signal = format!("kill -s TERM {}", self.child.id().unwrap());
        let mut kill = Command::new("sh");
        let sent = kill.args(["-c", &signal]).kill_on_drop(true).status();
        assert!(limited("signal", sent).await.unwrap().success());
    }
    async fn finish(mut self) -> Finished {
        limited("exit", async {
            let mut stdout = String::new();
            let mut output = self.child.stdout.take().unwrap();
            let (read, ()) = tokio::join!(output.read_to_string(&mut stdout), async {
                while self.next_line().await.is_some() {}
            });
            read.unwrap();
            Finished {
                status: self.child.wait().await.unwrap(),
                stdout,
                stderr: self.stderr,
            }
        })
        .await
    }
    /// The program must stop with status 1 before it listens and name the reason on stderr.
    async fn refuses(mut self, phrases: &[&str]) {
        assert!(!self.listens().await, "the service started");
        let end = self.finish().await;
        assert_eq!(end.status.code(), Some(1));
        assert_eq!(end.stdout, "", "errors belong on stderr");
        for phrase in phrases {
            assert!(end.stderr.contains(phrase), "{phrase:?} is missing");
        }
        assert!(!end.stderr.contains(REUSED), "a credential was printed");
    }
}

#[derive(Clone, Copy, Debug)]
enum Service {
    Api,
    Registry,
}
impl Service {
    const ALL: [Self; 2] = [Self::Api, Self::Registry];
    fn arguments(self) -> &'static [&'static str] {
        match self {
            Self::Api => &[],
            Self::Registry => &["registry-serve", "registry.yaml"],
        }
    }
    /// The API finds its default file name in the working directory.
    fn file(self) -> &'static str {
        match self {
            Self::Api => "sirius-api-config.yaml",
            Self::Registry => "registry.yaml",
        }
    }
    /// A valid configuration with one background worker, which calls `remote` when it starts.
    fn config(self, remote: SocketAddr) -> Value {
        match self {
            Self::Api => {
                let mut config = region("hk");
                config["listen"] = json!(SocketAddr::from(ANY_PORT));
                config["endpoint"] = json!(format!("https://{remote}"));
                config["master_directory"] = json!("master");
                config["master_update"] = json!({
                    "cdn_authorization": "none",
                    "key_hex_env": "SIRIUS_MASTER_KEY_HEX",
                    "iv_hex_env": "SIRIUS_MASTER_IV_HEX",
                    "interval_seconds": 86400,
                });
                config
            }
            Self::Registry => json!({
                "listen": SocketAddr::from(ANY_PORT),
                "token_env": "SIRIUS_REGISTRY_TOKEN",
                "scope": {"region": "hk", "environment": "release", "platform": "Android"},
                "backend": {"kind": "files", "directory": "master"},
                "owner": {
                    "internal_token_env": "SIRIUS_REGISTRY_INTERNAL_TOKEN",
                    "source": {
                        "origin": format!("http://{remote}"),
                        "allow_http": true,
                        "token_env": "SIRIUS_MASTER_OWNER_TOKEN",
                        "interval_seconds": 86400,
                    },
                },
            }),
        }
    }
    /// JSON is valid YAML and needs no special quoting for Windows paths.
    fn spawn(self, directory: &Path, config: &Value, environment: &[(&str, &str)]) -> Program {
        std::fs::write(directory.join(self.file()), config.to_string()).unwrap();
        Program::spawn(directory, self.arguments(), environment)
    }
    async fn start(
        self,
        directory: &Path,
        config: Value,
        environment: &[(&str, &str)],
    ) -> (Program, SocketAddr) {
        let (program, [address]) = self
            .start_at(["listen"], directory, config, environment)
            .await;
        (program, address)
    }
    /// Starts with a free port for each of these settings. Another process can take a port before the
    /// program binds it, so that one failure is tried again.
    async fn start_at<const N: usize>(
        self,
        settings: [&str; N],
        directory: &Path,
        mut config: Value,
        environment: &[(&str, &str)],
    ) -> (Program, [SocketAddr; N]) {
        for _ in 0..5 {
            // All of them are taken together, so that they differ.
            let free = settings.map(|_| TcpListener::bind(ANY_PORT).unwrap());
            let addresses = free.map(|listener| listener.local_addr().unwrap());
            for (setting, address) in settings.iter().zip(addresses) {
                config[*setting] = json!(address);
            }
            let mut program = self.spawn(directory, &config, environment);
            if program.listens().await {
                return (program, addresses);
            }
            let end = program.finish().await;
            assert!(
                end.stderr.contains(&address_in_use()),
                "{self:?} did not start"
            );
        }
        panic!("{self:?} found no free port");
    }
}

fn region(name: &str) -> Value {
    let variable = |kind: &str| format!("SIRIUS_{}_{kind}_TOKEN", name.to_uppercase());
    json!({
        "region": name,
        "environment": "release",
        "endpoint": "https://game.example.invalid",
        "client_version": "1.0.3",
        "protocol_directory": concat!(env!("CARGO_MANIFEST_DIR"), "/protocol/global/1.0.3"),
        "api_token_env": variable("API"),
        "internal_token_env": variable("INTERNAL"),
        "peer_token_env": variable("PEER"),
        "default_cdn_root": "https://cdn.example.invalid",
        "cdn_credential_env": {},
    })
}
fn two_regions() -> Value {
    json!({
        "listen": SocketAddr::from(ANY_PORT),
        "regions": {"hk": region("hk"), "en": region("en")},
    })
}
/// The words of this operating system for a taken address, without the error number.
fn address_in_use() -> String {
    let taken = TcpListener::bind(ANY_PORT).unwrap();
    let error = TcpListener::bind(taken.local_addr().unwrap()).unwrap_err();
    let text = error.to_string();
    text.split(" (os error").next().unwrap().to_owned()
}
async fn get(address: SocketAddr, path: &str) -> (u16, String) {
    get_with(address, path, None).await
}
async fn get_with(address: SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    limited(path, async {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut request = client.get(format!("http://{address}{path}"));
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.text().await.unwrap())
    })
    .await
}

#[tokio::test]
async fn missing_configuration_file_stops_the_start() {
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let file = format!("Error: invalid configuration {}: ", service.file());
        Program::spawn(directory.path(), service.arguments(), &[])
            .refuses(&[&file, "the file cannot be read: "])
            .await;
    }
    // A named file that is missing is never replaced by the default one.
    let directory = tempfile::tempdir().unwrap();
    Service::Api
        .spawn(
            directory.path(),
            &two_regions(),
            &[("SIRIUS_CONFIG_PATH", "elsewhere.yaml")],
        )
        .refuses(&["Error: invalid configuration elsewhere.yaml: the file cannot be read: "])
        .await;
}

#[tokio::test]
async fn broken_yaml_stops_the_start_without_quoting_the_file() {
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join(service.file());
        let valid = service.config(ANY_PORT.into());
        for (text, place) in [
            (format!("{valid}\npasted: [{REUSED}\n"), "\n"),
            (
                format!("listen: 1\npasted: [{REUSED}\n"),
                "at line 3 column 1, while parsing",
            ),
        ] {
            std::fs::write(&file, text).unwrap();
            Program::spawn(directory.path(), service.arguments(), &[])
                .refuses(&["configuration", "the file is not valid YAML: ", place])
                .await;
        }
    }
}

/// An event is cut after 1024 bytes and a terminal shows lines, so no setting shares either.
#[tokio::test]
async fn every_unusable_setting_has_a_line_and_an_event() {
    let mut config = two_regions();
    config["regions"]["hk"]["environment"] = json!(REUSED.to_owned() + "/");
    config["regions"]["en"]["region"] = json!("cn");
    config["regions"]["en"]["upstream"] = json!({"timeout_ms": 1});
    let directory = tempfile::tempdir().unwrap();
    let environment = "must have letters, digits and hyphens only";
    let reserved = "cn is reserved; no verified endpoint or protocol is available";
    let event = |setting: &str, text: &str| {
        let code = r#""error_code":"invalid_configuration""#;
        format!(r#"{{{code},"message":"{text}","setting":"{setting}"}}"#)
    };
    Service::Api
        .spawn(directory.path(), &config, &[])
        .refuses(&[
            "\nregions: the key of the region cn must be its name\n",
            "\nregions.cn.upstream.timeout_ms: must be 100 to 300000\n",
            &format!("\nregions.cn.region: {reserved}\n"),
            &format!("\nregions.hk.environment: {environment}\n"),
            &event("regions.cn.region", reserved),
            &event("regions.hk.environment", environment),
            r#""error_code":"operation_failed""#,
        ])
        .await;
    // The registry has its own way to its file and its log.
    let mut config = Service::Registry.config(ANY_PORT.into());
    config["owner"]["internal_token_env"] = json!("SIRIUS_UNSET_ONE");
    config["owner"]["source"]["token_env"] = json!("SIRIUS_UNSET_TWO");
    Service::Registry
        .spawn(directory.path(), &config, &[])
        .refuses(&[
            "\nowner.internal_token_env: environment variable SIRIUS_UNSET_ONE is not set\n",
            "\nowner.source.token_env: environment variable SIRIUS_UNSET_TWO is not set\n",
            &event(
                "owner.source.token_env",
                "environment variable SIRIUS_UNSET_TWO is not set",
            ),
            r#""error_code":"operation_failed""#,
        ])
        .await;
}

#[tokio::test]
async fn taken_port_stops_the_start_before_any_worker_runs() {
    let reason = address_in_use();
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let taken = TcpListener::bind(ANY_PORT).unwrap();
        let remote = TcpListener::bind(ANY_PORT).unwrap();
        remote.set_nonblocking(true).unwrap();
        let mut config = service.config(remote.local_addr().unwrap());
        config["listen"] = json!(taken.local_addr().unwrap());
        service
            .spawn(directory.path(), &config, &[])
            .refuses(&[&reason])
            .await;
        let request = remote.accept();
        assert!(
            matches!(&request, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "{service:?} started its worker without a listener: {request:?}"
        );
    }
}

/// The first port is free, so this one alone has to keep the worker from running.
#[tokio::test]
async fn a_taken_internal_port_stops_the_start_before_any_worker_runs() {
    let reason = address_in_use();
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let taken = TcpListener::bind(ANY_PORT).unwrap();
        let taken = (taken.local_addr().unwrap(), taken);
        let remote = TcpListener::bind(ANY_PORT).unwrap();
        remote.set_nonblocking(true).unwrap();
        let mut config = service.config(remote.local_addr().unwrap());
        config["internal_listen"] = json!(taken.0);
        service
            .spawn(directory.path(), &config, &[])
            .refuses(&[&format!("cannot use {}: ", taken.0), &reason])
            .await;
        let request = remote.accept();
        assert!(
            matches!(&request, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "{service:?} started its worker without a listener: {request:?}"
        );
    }
}

#[tokio::test]
async fn two_listeners_for_one_address_stop_the_start() {
    let taken = TcpListener::bind(ANY_PORT).unwrap().local_addr().unwrap();
    let everywhere = SocketAddr::from((Ipv4Addr::UNSPECIFIED, taken.port()));
    for service in Service::ALL {
        for (listen, internal) in [(taken, taken), (everywhere, taken), (taken, everywhere)] {
            let directory = tempfile::tempdir().unwrap();
            let mut config = service.config(ANY_PORT.into());
            config["listen"] = json!(listen);
            config["internal_listen"] = json!(internal);
            service
                .spawn(directory.path(), &config, &[])
                .refuses(&[
                    "Error: invalid configuration",
                    "internal_listen: must be another address",
                ])
                .await;
        }
    }
}

#[tokio::test]
async fn equal_public_and_internal_tokens_stop_the_start() {
    for (service, variables, reason) in [
        (
            Service::Api,
            ["SIRIUS_HK_API_TOKEN", "SIRIUS_HK_INTERNAL_TOKEN"],
            "Error: invalid configuration: internal_token_env: must not hold the same credential \
             as api_token_env\n",
        ),
        (
            Service::Registry,
            ["SIRIUS_REGISTRY_TOKEN", "SIRIUS_REGISTRY_INTERNAL_TOKEN"],
            "Error: invalid configuration: owner.internal_token_env: must not hold the same \
             credential as token_env\n",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        service
            .spawn(
                directory.path(),
                &service.config(ANY_PORT.into()),
                &variables.map(|name| (name, REUSED)),
            )
            .refuses(&[reason])
            .await;
    }
}

/// It would open every route that the full token opens, and not one.
#[tokio::test]
async fn a_narrow_token_equal_to_the_full_one_stops_the_start() {
    const VARIABLE: &str = "SIRIUS_MASTER_NOTIFY_TOKEN";
    for (service, section, full) in [
        (Service::Api, "", "SIRIUS_HK_INTERNAL_TOKEN"),
        (
            Service::Registry,
            "owner.",
            "SIRIUS_REGISTRY_INTERNAL_TOKEN",
        ),
    ] {
        let mut config = service.config(ANY_PORT.into());
        let parent = match service {
            Service::Api => &mut config,
            Service::Registry => &mut config["owner"],
        };
        parent["internal_token_envs"] = json!({ "master_notify": VARIABLE });
        let reason = format!(
            "Error: invalid configuration: {section}internal_token_envs.master_notify: must not \
             hold the same credential as {section}internal_token_env\n"
        );
        let directory = tempfile::tempdir().unwrap();
        service
            .spawn(
                directory.path(),
                &config,
                &[(VARIABLE, REUSED), (full, REUSED)],
            )
            .refuses(&[&reason])
            .await;
    }
}

#[tokio::test]
async fn equal_tokens_across_regions_stop_the_start() {
    for (variables, setting, other) in [
        (
            ["SIRIUS_HK_API_TOKEN", "SIRIUS_EN_INTERNAL_TOKEN"],
            "api_token_env",
            "internal_token_env",
        ),
        (
            ["SIRIUS_HK_INTERNAL_TOKEN", "SIRIUS_EN_API_TOKEN"],
            "internal_token_env",
            "api_token_env",
        ),
        (
            ["SIRIUS_HK_PEER_TOKEN", "SIRIUS_EN_PEER_TOKEN"],
            "peer_token_env",
            "peer_token_env",
        ),
    ] {
        let reason = format!(
            "Error: invalid configuration: regions.hk.{setting}: must not hold the same \
             credential as regions.en.{other}\n"
        );
        let directory = tempfile::tempdir().unwrap();
        Service::Api
            .spawn(
                directory.path(),
                &two_regions(),
                &variables.map(|name| (name, REUSED)),
            )
            .refuses(&[&reason])
            .await;
    }
}

/// Git reads its variables only when it pushes. The service and each command that reads the same
/// configuration look at them before they do anything else.
#[tokio::test]
async fn an_unusable_git_remote_variable_stops_the_service_and_every_command() {
    const VARIABLE: &str = "SIRIUS_HK_GIT_AUTHORIZATION";
    let mut config = Service::Api.config(ANY_PORT.into());
    config["master_git"] = json!({
        "state_directory": "git",
        "remote": {
            "url": "https://git.example.invalid/master.git",
            "authorization_env": VARIABLE,
        },
    });
    let other = "https://git.example.invalid/other.git";
    for arguments in [
        &[][..],
        &["master-git-commit", "state"],
        &["master-git-push", "state", other],
        &["master-git-adopt", "state", other],
        &["master-update"],
        &["master-sync"],
        &["global-account", "verify", "--account", "guest"],
    ] {
        // Unset, and without the name of the header.
        for (environment, reason) in [
            (&[][..], "is not set\n"),
            (&[(VARIABLE, REUSED)], "must hold a whole header: "),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let file = directory.path().join(Service::Api.file());
            std::fs::write(file, config.to_string()).unwrap();
            Program::spawn(directory.path(), arguments, environment)
                .refuses(&[
                    "master_git.remote.authorization_env: ",
                    &format!("environment variable {VARIABLE} {reason}"),
                ])
                .await;
        }
    }
}

/// The documented exception, and the proof that only the token values refuse the starts above.
#[tokio::test]
async fn regions_may_share_a_public_token() {
    let directory = tempfile::tempdir().unwrap();
    let shared = ["SIRIUS_HK_API_TOKEN", "SIRIUS_EN_API_TOKEN"].map(|name| (name, REUSED));
    let (_program, address) = Service::Api
        .start(directory.path(), two_regions(), &shared)
        .await;
    assert_eq!(get(address, "/health").await.0, 200);
}

#[tokio::test]
async fn registry_serve_starts_and_answers() {
    let directory = tempfile::tempdir().unwrap();
    let remote = TcpListener::bind(ANY_PORT).unwrap();
    let config = Service::Registry.config(remote.local_addr().unwrap());
    let (_program, address) = Service::Registry.start(directory.path(), config, &[]).await;
    let (status, body) = get(address, "/health").await;
    assert_eq!(status, 200);
    let health: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["service"], "sirius-master-registry");
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(get(address, "/api/v1/master-data/manifest").await.0, 401);
}

/// 1.3.7 started with such a password. No connection is made before a request needs one.
#[tokio::test]
async fn a_password_with_letters_outside_of_ascii_does_not_stop_the_start() {
    const PASSWORD: (&str, &str) = (
        "SIRIUS_DATABASE_PASSWORD",
        "pass\u{fc}wort \u{5bc6}\u{7801}",
    );
    let connection = json!({
        "host": "127.0.0.1",
        "port": 9,
        "database": "sirius",
        "username": "sirius",
        "password_env": PASSWORD.0,
        "plaintext_loopback": true,
    });
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let remote = TcpListener::bind(ANY_PORT).unwrap();
        let connection = &connection;
        let mut config = service.config(remote.local_addr().unwrap());
        match service {
            Service::Api => {
                config["master_database"] = json!({"connection": connection});
            }
            Service::Registry => {
                config["backend"] = json!({"kind": "postgres", "connection": connection});
                config["owner"]["staging_directory"] = json!("staging");
            }
        }
        let (_program, address) = service.start(directory.path(), config, &[PASSWORD]).await;
        assert_eq!(get(address, "/health").await.0, 200, "{service:?}");
    }
}

/// Both files have the section at their root, and only it opens the route.
#[tokio::test]
async fn a_service_tells_the_health_of_its_region_when_configured() {
    for (service, worker) in [
        (Service::Api, "master_update"),
        (Service::Registry, "master_sync"),
    ] {
        for (access, expected) in [(None, 404), (Some("internal"), 401), (Some("public"), 200)] {
            let directory = tempfile::tempdir().unwrap();
            let remote = TcpListener::bind(ANY_PORT).unwrap();
            let mut config = service.config(remote.local_addr().unwrap());
            if let Some(access) = access {
                config["region_health"] = json!({ "access": access });
            }
            let (_program, address) = service.start(directory.path(), config, &[]).await;
            let (status, body) = get(address, "/health/regions").await;
            assert_eq!(status, expected, "{service:?} {access:?}");
            if status == 200 {
                let health: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(health["status"], "ok");
                let region = &health["regions"]["hk"];
                assert_eq!(region["state"], "not_observed");
                assert_eq!(region["workers"][worker]["consecutive_failures"], 0);
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn sigterm_ends_a_service_with_a_busy_worker_and_status_zero() {
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let remote = tokio::net::TcpListener::bind(ANY_PORT).await.unwrap();
        let config = service.config(remote.local_addr().unwrap());
        let (program, address) = service.start(directory.path(), config, &[]).await;
        // The worker now waits for an answer that never comes.
        let _request = limited("worker request", remote.accept()).await.unwrap();
        assert_eq!(get(address, "/health").await.0, 200);
        program.terminate().await;
        let end = program.finish().await;
        assert_eq!(end.status.code(), Some(0), "{service:?}: {}", end.status);
        assert_eq!(end.stdout, "", "events belong on stderr");
    }
}

/// Whoever has the token gets the same answer at the first port as for a path that does not exist.
#[cfg(unix)]
#[tokio::test]
async fn internal_routes_move_to_their_own_port_and_both_ports_end_with_the_service() {
    for (service, public, internal, tokens) in [
        (
            Service::Api,
            "/api/v1/regions",
            "/internal/v1/master-data/updater",
            ["hk-public", "hk-internal"],
        ),
        (
            Service::Registry,
            "/api/v1/master-data/manifest",
            "/internal/v1/master-data/updater",
            ["registry-public", "registry-internal"],
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let remote = tokio::net::TcpListener::bind(ANY_PORT).await.unwrap();
        let config = service.config(remote.local_addr().unwrap());
        let settings = ["listen", "internal_listen"];
        let (mut program, [first, second]) = service
            .start_at(settings, directory.path(), config, &[])
            .await;
        // The worker runs, and the program tells the second address as well.
        let _request = limited("worker request", remote.accept()).await.unwrap();
        while !program.stderr.contains(&second.to_string()) {
            limited("second address", program.next_line())
                .await
                .unwrap();
        }
        let [read, administer] = tokens.map(Some);
        let unknown = get_with(first, "/no/such/path", administer).await;
        assert_eq!(unknown.0, 404);
        assert_eq!(get_with(first, internal, administer).await, unknown);
        assert_eq!(get_with(second, internal, administer).await.0, 200);
        assert_eq!(get_with(second, internal, read).await.0, 401);
        assert_eq!(get_with(second, public, read).await, unknown);
        assert!(![401, 404].contains(&get_with(first, public, read).await.0));
        for address in [first, second] {
            assert_eq!(get(address, "/health").await.0, 200);
        }
        program.terminate().await;
        let end = program.finish().await;
        assert_eq!(end.status.code(), Some(0), "{service:?}: {}", end.status);
        for address in [first, second] {
            assert!(std::net::TcpStream::connect(address).is_err(), "{address}");
        }
    }
}

/// A named pipe takes the place of a file, so that the program waits when it opens it.
#[cfg(unix)]
async fn named_pipe(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().await;
    assert!(made.unwrap().success());
}
/// Ends when the program has opened the pipe. It reads on until the result is dropped.
#[cfg(unix)]
async fn opened(path: &Path) -> tokio::net::unix::pipe::Sender {
    limited("open", async {
        loop {
            // Refused as long as nobody reads.
            match tokio::net::unix::pipe::OpenOptions::new().open_sender(path) {
                Ok(pipe) => return pipe,
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
}

/// `docker stop` can come while the service still reads its configuration.
#[cfg(unix)]
#[tokio::test]
async fn sigterm_during_the_start_ends_with_status_zero() {
    for service in Service::ALL {
        let directory = tempfile::tempdir().unwrap();
        let config = service.config(ANY_PORT.into()).to_string();
        let file = directory.path().join(service.file());
        named_pipe(&file).await;
        let program = Program::spawn(directory.path(), service.arguments(), &[]);
        let mut pipe = opened(&file).await;
        if matches!(service, Service::Api) {
            // The log takes its section from the same file first. The service opens another pipe.
            let next = directory.path().join("next");
            named_pipe(&next).await;
            std::fs::rename(&next, &file).unwrap();
            pipe.write_all(config.as_bytes()).await.unwrap();
            drop(pipe);
            pipe = opened(&file).await;
        }
        program.terminate().await;
        pipe.write_all(config.as_bytes()).await.unwrap();
        drop(pipe);
        let end = program.finish().await;
        assert_eq!(end.status.code(), Some(0), "{service:?}: {}", end.status);
        assert_eq!(end.stdout, "", "events belong on stderr");
    }
}

#[tokio::test]
async fn every_command_prints_its_usage_without_a_configuration() {
    let directory = tempfile::tempdir().unwrap();
    for (arguments, phrase) in [
        (&["registry-serve"][..], "registry-serve REGISTRY_CONFIG"),
        (&["master-db-import"], "master-db-import"),
        (&["master-db-migrate"], "master-db-migrate DATABASE_CONFIG"),
        (
            &["master-import", "in"],
            "master-import ENCRYPTED_DIRECTORY",
        ),
        (&["master-update", "extra"], "master-update"),
        (&["master-sync", "extra"], "master-sync"),
        (&["master-git-commit"], "master-git-commit GIT_STATE"),
        (&["master-git-push", "state"], "master-git-push GIT_STATE"),
        (&["master-git-adopt", "state"], "master-git-adopt GIT_STATE"),
        (
            &["asset-dispatch-status"],
            "asset-dispatch-status STATE_DIRECTORY",
        ),
        (
            &["asset-dispatch-adopt", "state"],
            "asset-dispatch-adopt STATE_DIRECTORY",
        ),
        (
            &["asset-dispatch-archive", "state"],
            "asset-dispatch-archive STATE_DIRECTORY",
        ),
        (
            &["asset-dispatch-entry", "state"],
            "asset-dispatch-entry STATE_DIRECTORY",
        ),
        (&["global-account"], "global-account bootstrap"),
        (&["global-account", "bootstrap"], "--device DEVICE_FILE"),
        (&["global-account", "verify"], "global-account verify"),
        (&["no-such-command"], "master-import"),
    ] {
        Program::spawn(directory.path(), arguments, &[])
            .refuses(&["usage: sirius-api-proxy", phrase])
            .await;
    }
}
