//! Git must not maintain the state repository on its own.

use crate::{
    repository::Repository, state::StateDirectory, transfer, CommitPolicy, Options, Remote,
};
use sirius_master::fixtures::registry_scope;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// A managed state directory with an empty repository.
async fn managed(directory: &Path) -> Repository {
    let state = StateDirectory::own(directory, &registry_scope()).unwrap();
    let repository = Repository::open(state, &Options::default(), CommitPolicy::default())
        .await
        .unwrap();
    assert!(repository.head().await.unwrap().is_none());
    repository
}
async fn git(repository: &Repository, args: &[&str], input: &str) -> String {
    let args = args.iter().map(OsString::from).collect();
    let output = repository.git_with_input(args, input.as_bytes()).await;
    String::from_utf8(output.unwrap())
        .unwrap()
        .trim()
        .to_owned()
}
fn packs(directory: PathBuf) -> usize {
    std::fs::read_dir(directory.join("repository.git/objects/pack"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension() == Some("pack".as_ref()))
        .count()
}

#[tokio::test]
async fn git_child_receives_disabled_automatic_maintenance() {
    let root = tempfile::tempdir().unwrap();
    let owned = managed(&root.path().join("state")).await;
    for (key, value) in [("maintenance.auto", "false"), ("gc.auto", "0")] {
        // Even a repository that asks for it is not maintained.
        git(&owned, &["config", key, "1"], "").await;
        assert_eq!(
            git(&owned, &["config", "--show-origin", "--get", key], "").await,
            format!("command line:\t{value}")
        );
    }
}

#[tokio::test]
async fn fetch_never_repacks_the_state_repository() {
    let root = tempfile::tempdir().unwrap();
    let origin = managed(&root.path().join("origin")).await;
    let blob = git(&origin, &["hash-object", "-w", "--stdin"], "[]").await;
    let tree = format!("100644 blob {blob}\tTable.json\n");
    let tree = git(&origin, &["mktree"], &tree).await;
    let head = git(&origin, &["commit-tree", &tree, "-m", "remote"], "").await;
    origin.advance(&head, None).await.unwrap();

    let state = managed(&root.path().join("state")).await;
    // This task has its own threshold and ignores `gc.auto`, like the default strategy since
    // Git 2.54. Here it always runs, and in the foreground, so its result is visible as soon
    // as the fetch returns.
    for (key, value) in [
        ("maintenance.loose-objects.enabled", "true"),
        ("maintenance.loose-objects.auto", "-1"),
        ("maintenance.autoDetach", "false"),
        ("gc.autoDetach", "false"),
    ] {
        git(&state, &["config", key, value], "").await;
    }
    let packs = || packs(root.path().join("state"));
    let remote = Remote {
        url: url::Url::from_directory_path(root.path().join("origin/repository.git"))
            .unwrap()
            .into(),
        authorization_env: None,
        proxy_url_env: None,
        allow_http: false,
        allow_file: true,
    };
    transfer::fetch(&state, &remote, &head).await.unwrap();
    assert_eq!(packs(), 0);

    // The same fetch with maintenance switched on again: the check above is not vacuous.
    let mut args = remote.options();
    args.extend(["-c", "maintenance.auto=true", "fetch", &remote.url].map(OsString::from));
    state.git(args).await.unwrap();
    assert_ne!(packs(), 0);
}
