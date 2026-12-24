//! Local repositories that stand for the remote, and what tests read and write in them.

use crate::Remote;
use sirius_testkit::git::git_output;

/// A local bare repository reached over `file://`, for offline remote Git tests.
pub(super) fn adopt_remote(path: &std::path::Path) -> Remote {
    assert!(std::process::Command::new("git")
        .args(["init", "--bare", "--quiet"])
        .arg(path)
        .status()
        .unwrap()
        .success());
    Remote {
        proxy_url_env: None,
        url: url::Url::from_directory_path(path).unwrap().to_string(),
        authorization_env: None,
        allow_http: false,
        allow_file: true,
    }
}

pub(super) fn adopt_git(repository: &std::path::Path, args: &[&str], input: &[u8]) -> String {
    use std::io::Write;
    let mut child = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(repository)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@localhost",
        ])
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{args:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Commit `entries` (`mode type oid\tname` lines) on `parent` and point `branch` at it.
pub(super) fn adopt_fixture_commit(
    repository: &std::path::Path,
    branch: &str,
    entries: &[String],
    parent: Option<&str>,
    message: &str,
) -> String {
    let tree = adopt_git(repository, &["mktree"], entries.join("\n").as_bytes());
    let mut args = vec!["commit-tree", &tree, "-m", message];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let commit = adopt_git(repository, &args, b"");
    adopt_git(
        repository,
        &["update-ref", &format!("refs/heads/{branch}"), &commit],
        b"",
    );
    commit
}

pub(super) fn adopt_tree_entries(repository: &std::path::Path, commit: &str) -> Vec<String> {
    adopt_git(repository, &["ls-tree", commit], b"")
        .lines()
        .map(str::to_owned)
        .collect()
}

pub(super) fn adopt_local_ref(state: &std::path::Path, branch: &str) -> Option<String> {
    git_output(
        &state.join("repository.git"),
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .map(|s| s.trim().to_owned())
}
