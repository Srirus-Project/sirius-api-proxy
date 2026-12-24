//! What a configuration may look like, judged by its text alone: no variable is read. Every problem
//! is reported, in the order of the checks below.
use super::{credentials, Config, DeploymentConfig, MultiConfig};
use sirius_core::problems::{collect, ConfigProblems, Problems};
use sirius_global_sdk::OriginPolicy;
use sirius_http::{access_log, endpoints, listener::TlsConfig, metrics};
use std::path::Path;

impl DeploymentConfig {
    pub fn validate(&self) -> Result<(), ConfigProblems> {
        collect(|problems| {
            let process = self.process();
            endpoints::check(problems, process.listen, process.internal_listen);
            match self {
                Self::Single(c) => c.check(problems),
                Self::Multi(m) => m.check(problems),
            }
        })
    }
}

impl MultiConfig {
    fn check(&self, problems: &mut Problems) {
        check_process(
            problems,
            self.logging.as_ref(),
            self.tls.as_ref(),
            self.access_log.as_ref(),
            self.metrics.as_ref(),
        );
        problems.unless(
            (1..=4).contains(&self.regions.len()),
            "regions",
            "must have 1 to 4 regions",
        );
        for (name, c) in &self.regions {
            // The key itself could be anything, so it is not repeated.
            if name != c.region.name() {
                let message = format!("the key of the region {} must be its name", c.region.name());
                problems.push("regions", message);
            }
        }
        for (path, c) in self.paths() {
            problems.within(&path, |problems| {
                c.check_deployment_keys(problems);
                c.check(problems);
            });
        }
        self.check_separation(problems);
    }
    /// Each region owns its Master state: snapshot directories, Git state directories and Git remotes
    /// are never shared between regions.
    fn check_separation(&self, problems: &mut Problems) {
        let mut directories = Unshared::default();
        let mut remotes = Unshared::default();
        for (path, c) in self.paths() {
            if let Some(directory) = &c.master_directory {
                let setting = format!("{path}.master_directory");
                directories.add(problems, setting, directory.as_path());
            }
            if let Some(git) = &c.master_git {
                let setting = format!("{path}.master_git.state_directory");
                directories.add(problems, setting, &git.state_directory);
                if let Some(remote) = &git.remote {
                    let setting = format!("{path}.master_git.remote.url");
                    remotes.add(problems, setting, remote.url.trim_end_matches('/'));
                }
            }
        }
        // The regions share one SDK session per identity, so one state directory.
        let logins = self.paths().filter_map(|(path, c)| {
            let login = c.global_login.as_ref()?;
            Some((path, &login.state_directory))
        });
        let mut first: Option<(String, _)> = None;
        for (path, directory) in logins {
            match &first {
                None => first = Some((path, directory)),
                Some((_, same)) if *same == directory => {}
                Some((other, _)) => problems.push(
                    &format!("{path}.global_login.state_directory"),
                    format!("must be the same as {other}.global_login.state_directory"),
                ),
            }
        }
    }
}
/// Values of which every region has its own, with the settings that name them.
struct Unshared<T>(Vec<(String, T)>);
impl<T> Default for Unshared<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<T: PartialEq> Unshared<T> {
    fn add(&mut self, problems: &mut Problems, setting: String, value: T) {
        if let Some((other, _)) = self.0.iter().find(|(_, known)| *known == value) {
            problems.push(&setting, format!("must not be the same as {other}"));
        }
        self.0.push((setting, value));
    }
}

impl Config {
    pub fn check(&self, problems: &mut Problems) {
        self.check_nodes_and_clients(problems);
        check_process(
            problems,
            self.logging.as_ref(),
            self.tls.as_ref(),
            self.access_log.as_ref(),
            self.metrics.as_ref(),
        );
        self.check_publication(problems);
        let game = self.game_settings();
        game.check_accounts_and_calls(problems, OriginPolicy::Official);
        self.check_update(problems);
        game.check_services(problems);
    }
    /// For a region among several: what the process has once stands at the root.
    fn check_deployment_keys(&self, problems: &mut Problems) {
        for (key, present) in [
            ("listen", self.listen.is_some()),
            ("internal_listen", self.internal_listen.is_some()),
            ("tls", self.tls.is_some()),
            ("logging", self.logging.is_some()),
            ("access_log", self.access_log.is_some()),
            ("http_compression", self.http_compression.is_some()),
            ("metrics", self.metrics.is_some()),
            ("region_health", self.region_health.is_some()),
        ] {
            problems.unless(!present, key, "belongs at the root of the file");
        }
    }
    fn check_nodes_and_clients(&self, problems: &mut Problems) {
        credentials::check_references(problems, self);
        if let Some(routing) = &self.node_routing {
            problems.within("node_routing", |problems| {
                routing.check(problems, self.region);
            });
        }
        if let Some(auth) = &self.client_auth {
            problems.within("client_auth", |problems| auth.check(problems));
        }
        if let Some(dispatch) = &self.asset_dispatch {
            problems.within("asset_dispatch", |problems| dispatch.check(problems));
        }
    }
    /// Everything that takes Master data from another service or passes it on.
    fn check_publication(&self, problems: &mut Problems) {
        let directory = self.master_directory.as_deref();
        if let Some(database) = &self.master_database {
            problems.within("master_database", |problems| {
                database.check(problems, self.region, directory);
            });
        }
        if let Some(git) = &self.master_git {
            problems.within("master_git", |problems| {
                git.check(problems, self.region, directory);
            });
        }
        if let Some(notify) = &self.master_notify {
            problems.within("master_notify", |problems| {
                notify.check(problems, &self.scope(), directory);
            });
        }
        let writable = directory.is_some_and(|p| !p.as_os_str().is_empty());
        if let Some(sync) = &self.master_sync {
            problems.within("master_sync", |problems| {
                sync.check(problems);
                problems.unless(
                    self.master_update.is_none(),
                    "",
                    "excludes master_update: one of them writes the Master data",
                );
                problems.unless(writable, "", "needs the master_directory of the region");
            });
        }
        if let Some(retention) = &self.master_retention {
            problems.within("master_retention", |problems| {
                retention.check(problems);
                problems.unless(writable, "", "needs the master_directory of the region");
                // Without a writer in this process the field would parse yet never apply.
                problems.unless(
                    self.master_update.is_some() || self.master_sync.is_some(),
                    "",
                    "needs master_update or master_sync",
                );
            });
        }
    }
    fn check_update(&self, problems: &mut Problems) {
        let supported = self.region.master_supported();
        let directory: Option<&Path> = self.master_directory.as_deref();
        if !supported {
            const NONE: &str = "is not available for this region";
            problems.unless(self.master_update.is_none(), "master_update", NONE);
            problems.unless(directory.is_none(), "master_directory", NONE);
        }
        if let Some(update) = &self.master_update {
            problems.within("master_update", |problems| {
                let credential = self.has_cdn_credential();
                update.check(problems, self.region, directory, credential);
            });
        }
    }
}

/// The sections that a process has once, also when it serves several regions.
fn check_process(
    problems: &mut Problems,
    logging: Option<&sirius_telemetry::Config>,
    tls: Option<&TlsConfig>,
    access_log: Option<&access_log::Config>,
    metrics: Option<&metrics::Config>,
) {
    if let Some(log) = logging {
        check_logging(problems, log);
    }
    if let Some(tls) = tls {
        problems.within("tls", |problems| tls.check(problems));
    }
    if let Some(log) = access_log {
        problems.within("access_log", |problems| log.check(problems));
    }
    if let Some(metrics) = metrics {
        problems.within("metrics", |problems| metrics.check(problems));
    }
}
/// The crate of the log knows no [`Problems`], so its answers become some here.
pub(super) fn check_logging(problems: &mut Problems, config: &sirius_telemetry::Config) {
    problems.within("logging", |problems| {
        for (setting, message) in config.problems() {
            problems.push(setting, message);
        }
    });
}
