//! One service of the deployment: its directory, its configuration and the program that runs in it.
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};

/// Longer than anything that a healthy service does at its start or stop.
const LIMIT: Duration = Duration::from_secs(60);

/// A program with the protocol bundles that it is shipped with.
pub struct Release {
    pub name: &'static str,
    pub program: PathBuf,
    pub protocol: PathBuf,
}

/// What a request for JSON was answered with.
#[derive(Debug, PartialEq)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
}

pub struct Service {
    name: &'static str,
    /// The working directory. Its content is what a container has in volumes.
    directory: PathBuf,
    arguments: &'static [&'static str],
    pub address: SocketAddr,
    environment: BTreeMap<String, String>,
    child: Option<Child>,
    runs: usize,
}

impl Service {
    /// Writes the configuration once. No later step changes it.
    pub fn new(
        name: &'static str,
        root: &Path,
        arguments: &'static [&'static str],
        configuration: &Value,
        environment: &BTreeMap<String, String>,
    ) -> Self {
        let directory = root.join(name);
        fs::create_dir_all(&directory).unwrap();
        let service = Self {
            name,
            directory,
            arguments,
            address: configuration["listen"].as_str().unwrap().parse().unwrap(),
            environment: environment.clone(),
            child: None,
            runs: 0,
        };
        service.write(service.file(), configuration);
        service
    }
    fn file(&self) -> &'static str {
        self.arguments.last().unwrap_or(&"sirius-api-config.yaml")
    }
    /// JSON is valid YAML.
    pub fn write(&self, file: &str, configuration: &Value) {
        let text = serde_json::to_string_pretty(configuration).unwrap();
        fs::write(self.directory.join(file), text).unwrap();
    }
    /// The file as it is on the disk.
    pub fn configuration(&self) -> Value {
        let text = fs::read(self.directory.join(self.file())).unwrap();
        serde_json::from_slice(&text).unwrap()
    }
    pub fn path(&self, below: &str) -> PathBuf {
        self.directory.join(below)
    }

    fn command(&self, release: &Release) -> Command {
        // An image brings its own bundles, wherever the volumes come from.
        let link = self.path("protocol");
        let _ = fs::remove_file(&link);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&release.protocol, &link).unwrap();
        let mut command = Command::new(&release.program);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("SIRIUS_") {
                command.env_remove(name);
            }
        }
        command
            .current_dir(&self.directory)
            .envs(&self.environment)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }
    /// Starts the service with its configuration, or with another file, and waits until it answers.
    pub async fn start(&mut self, release: &Release) {
        self.start_with(release, self.file()).await;
    }
    pub async fn start_with(&mut self, release: &Release, file: &str) {
        assert!(self.child.is_none(), "{} is running", self.name);
        self.runs += 1;
        let log = self.path(&format!("output-{}-{}.log", self.runs, release.name));
        let output = File::create(&log).unwrap();
        let mut child = self
            .with_file(release, file)
            .stdout(output.try_clone().unwrap())
            .stderr(output)
            .spawn()
            .unwrap();
        let started = tokio::time::Instant::now();
        while !matches!(
            self.get("/health", "").await,
            Some(Answer { status: 200, .. })
        ) {
            let ended = child.try_wait().unwrap();
            assert!(
                ended.is_none() && started.elapsed() < LIMIT,
                "{} did not start with {}:\n{}",
                self.name,
                release.name,
                fs::read_to_string(&log).unwrap()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.child = Some(child);
        println!("    {} runs {}", self.name, release.name);
    }
    /// The arguments name the file, or for the API the environment does.
    fn with_file(&self, release: &Release, file: &str) -> Command {
        let mut command = self.command(release);
        match self.arguments {
            [] => command.env("SIRIUS_CONFIG_PATH", file),
            [command_name, ..] => command.args([command_name, file]),
        };
        command
    }
    /// SIGTERM, as `docker stop` sends it. The service has to end by itself and without an error.
    pub async fn stop(&mut self) {
        let mut child = self.child.take().unwrap();
        let id = child.id().unwrap().to_string();
        // The program `kill` is not everywhere, but every shell has it.
        let kill = ["-c", "kill -TERM \"$0\"", &id];
        let sent = Command::new("sh").args(kill).status().await;
        assert!(sent.unwrap().success());
        let ended = tokio::time::timeout(LIMIT, child.wait()).await;
        let status = ended.unwrap_or_else(|_| panic!("{} did not stop", self.name));
        assert!(
            status.unwrap().success(),
            "{} ended with an error",
            self.name
        );
    }

    /// Every event that the service has logged in all its runs.
    pub fn events(&self) -> Vec<Value> {
        let mut events = Vec::new();
        for entry in fs::read_dir(&self.directory).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "log") {
                let text = fs::read_to_string(path).unwrap();
                // Not by lines, because 1.3.7 can write the end of a line after the next event.
                let found = serde_json::Deserializer::from_str(&text).into_iter();
                events.extend(found.map(|event| event.expect("an event")));
            }
        }
        events
    }

    /// Runs a command of the program in the directory of the service and answers its output.
    pub async fn command_output(&self, release: &Release, arguments: &[&str]) -> Value {
        let output = self.command(release).args(arguments).output();
        let output = output.await.unwrap();
        assert!(
            output.status.success(),
            "{} {arguments:?}:\n{}",
            release.name,
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
    /// The start has to end with status 1. Answers what the program printed.
    pub async fn refusal(&self, release: &Release, file: &str) -> String {
        let output = self.with_file(release, file).output();
        let output = tokio::time::timeout(LIMIT, output).await;
        let output = output.unwrap_or_else(|_| panic!("{} accepted {file}", release.name));
        let output = output.unwrap();
        assert_eq!(output.status.code(), Some(1), "{} {file}", release.name);
        String::from_utf8_lossy(&output.stderr).into_owned()
    }

    /// Nothing when nobody listens.
    pub async fn get(&self, path: &str, token: &str) -> Option<Answer> {
        get(
            self.address,
            path,
            ("authorization", format!("Bearer {token}")),
        )
        .await
    }
    pub async fn get_as_client(&self, path: &str, token: &str) -> Option<Answer> {
        get(self.address, path, ("x-sirius-token", token.to_owned())).await
    }
    /// The body of an answer with status 200.
    pub async fn read(&self, path: &str, token: &str) -> Result<Value, String> {
        match self.get(path, token).await {
            Some(Answer { status: 200, body }) => Ok(body),
            other => Err(format!("{} {path}: {other:?}", self.name)),
        }
    }
    pub async fn post(&self, path: &str, token: &str, body: Value) -> Answer {
        let request = client().post(format!("http://{}{path}", self.address));
        let request = request.header("authorization", format!("Bearer {token}"));
        let request = request.header("content-type", "application/json");
        answer(request.body(body.to_string())).await.unwrap()
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}
async fn answer(request: reqwest::RequestBuilder) -> Option<Answer> {
    let response = request.send().await.ok()?;
    let status = response.status().as_u16();
    let body = response.bytes().await.ok()?;
    let text = || Value::from(String::from_utf8_lossy(&body));
    let body = serde_json::from_slice(&body).unwrap_or_else(|_| text());
    Some(Answer { status, body })
}
/// GET with one header.
pub async fn get(address: SocketAddr, path: &str, header: (&str, String)) -> Option<Answer> {
    let request = client().get(format!("http://{address}{path}"));
    answer(request.header(header.0, header.1)).await
}
