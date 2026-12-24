//! Bytes that earlier releases wrote into state directories and repositories.

use crate::{commit_with_options, CommitPolicy, Layout, Options};
use sirius_master::fixtures::{install_plain_master, registry_scope};
use sirius_testkit::git::git_output;

/// Commits both layouts of one snapshot and compares everything that does not depend on the time.
#[tokio::test]
async fn master_git_recorded_trees_commits_and_marker_are_reproduced() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("master");
    let state = root.path().join("git");
    let repository = state.join("repository.git");
    install_plain_master(
        &source,
        "1.0.0",
        Some("asset-1"),
        &[
            ("MasterAlpha", b"[{\"id\":1,\"v\":1.0}]"),
            ("MasterBeta", b"{\"b\":[],\"a\":\"\\u00e9\"}"),
        ],
    );
    for (layout, branch, tree) in [
        (
            Layout::Native,
            "master-data",
            "49be5d716274761b1aee6fa557bb5be84edc52d4",
        ),
        (
            Layout::IndentedRoot,
            "main",
            "d1eaba251d3871c3ae076d5326e3b269a06b4a62",
        ),
    ] {
        let options = Options {
            layout,
            branch: branch.into(),
            ..Default::default()
        };
        let scope = registry_scope();
        let policy = CommitPolicy::default();
        let receipt = commit_with_options(&source, &state, scope, &policy, &options).await;
        let receipt = receipt.unwrap();
        let raw = git_output(&repository, &["cat-file", "commit", &receipt.commit]).unwrap();
        // The time and its zone are the last two fields of both identity lines.
        let lines = raw.lines().map(|line| match line.split_once(' ') {
            Some(("author" | "committer", _)) => line.rsplitn(3, ' ').last().unwrap(),
            _ => line,
        });
        assert_eq!(
            lines.collect::<Vec<_>>(),
            [
                &*format!("tree {tree}"),
                "author Sirius Master Publisher <sirius-master@localhost>",
                "committer Sirius Master Publisher <sirius-master@localhost>",
                "",
                "Sirius Master jp 1.0.0",
                "",
                "Sirius-Content-SHA256: \
                 5ca802d39f201b38adfbcc31d61d6af6d9743c6f86765c850e81b8028103c4bb",
            ]
        );
    }
    assert_eq!(
        std::fs::read_to_string(state.join("sirius-git.json")).unwrap(),
        r#"{"schema_version":1,"scope":{"environment":"release","platform":"iOS","region":"jp"}}"#,
    );
    let files = std::fs::read_dir(&state).unwrap();
    let mut files: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    files.sort();
    assert_eq!(files, ["owner.lock", "repository.git", "sirius-git.json"]);
}
