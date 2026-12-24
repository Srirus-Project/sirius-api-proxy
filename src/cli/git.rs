//! `master-git-*`: one publication or adoption, with the commit policy and the Git options of the
//! service. The remote is an argument; the one that the service pushes to is not used.
use super::{print, Outcome};
use crate::config;
use sirius_core::scope::Scope;
use sirius_master_git::{
    adopt_with_options, commit_with_options, publish_with_options, CommitPolicy, Options, Remote,
};
use std::{
    env::var_os,
    error::Error,
    path::{Path, PathBuf},
};

const USAGE: &str = "usage: sirius-api-proxy master-git-commit GIT_STATE_DIRECTORY | master-git-push GIT_STATE_DIRECTORY REMOTE_URL | master-git-adopt GIT_STATE_DIRECTORY REMOTE_URL";

pub async fn commit(args: &[&str]) -> Outcome {
    let [state] = args else {
        return Err(USAGE.into());
    };
    let settings = Settings::read()?;
    let receipt = commit_with_options(
        settings.source()?,
        Path::new(state),
        settings.scope.clone(),
        &settings.policy,
        &settings.options,
    )
    .await?;
    print(&receipt)
}

pub async fn push(args: &[&str]) -> Outcome {
    let [state, url] = args else {
        return Err(USAGE.into());
    };
    let settings = Settings::read()?;
    let receipt = publish_with_options(
        settings.source()?,
        Path::new(state),
        settings.scope.clone(),
        &remote(url),
        &settings.policy,
        &settings.options,
    )
    .await?;
    print(&receipt)
}

/// Uses only the scope, layout, branch and time budget: no Master directory, commit policy or
/// configured remote.
pub async fn adopt(args: &[&str]) -> Outcome {
    let [state, url] = args else {
        return Err(USAGE.into());
    };
    let settings = Settings::read()?;
    let adoption = adopt_with_options(
        Path::new(state),
        settings.scope,
        &remote(url),
        &settings.options,
    )
    .await?;
    print(&adoption)
}

struct Settings {
    scope: Scope,
    policy: CommitPolicy,
    options: Options,
    master_directory: Option<PathBuf>,
}
impl Settings {
    fn read() -> Result<Self, Box<dyn Error>> {
        let deployment = config::read_for_command()?;
        let config = deployment.single()?.config;
        let git = config.master_git.as_ref();
        let mut options = git.map(|g| g.options()).unwrap_or_default();
        options
            .apply_timeout_override(var_os("SIRIUS_MASTER_GIT_TIMEOUT_SECONDS").as_deref())
            .map_err(|_| "SIRIUS_MASTER_GIT_TIMEOUT_SECONDS must be an integer from 10 to 600")?;
        Ok(Self {
            scope: config.scope(),
            policy: git.map(|g| g.commit.clone()).unwrap_or_default(),
            options,
            master_directory: config.master_directory.clone(),
        })
    }
    /// The snapshots to publish.
    fn source(&self) -> Result<&Path, &'static str> {
        self.master_directory
            .as_deref()
            .ok_or("master_directory is required")
    }
}

/// Credentials and proxy are passed by environment variable name only, plain HTTP is never allowed,
/// and `file://` only as given.
fn remote(url: &str) -> Remote {
    let named = |name: &str| var_os(name).map(|_| name.to_owned());
    Remote {
        url: url.to_owned(),
        authorization_env: named("SIRIUS_MASTER_GIT_AUTHORIZATION"),
        proxy_url_env: named("SIRIUS_MASTER_GIT_PROXY_URL"),
        allow_http: false,
        allow_file: url.starts_with("file://"),
    }
}
