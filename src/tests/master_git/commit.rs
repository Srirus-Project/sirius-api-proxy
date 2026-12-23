//! Commits, messages, ownership and recorded state.

#[cfg(unix)]
use super::{adopt_fixture_commit, adopt_tree_entries};
use crate::tests::support::{
    git_output, global_scope, master_fixture, master_git_message, registry_fixture, registry_scope,
};
use serde_json::{json, Value};

#[cfg(any(unix, windows))]
#[tokio::test]
async fn master_git_commits_verified_content_reuses_identical_imports_and_preserves_history() {
    use crate::{master, master_git, master_registry as registry};
    let (_root, input, source, _) = registry_fixture();
    let destination = tempfile::tempdir().unwrap();
    let state = destination.path().join("git-state");
    let before = std::fs::read(source.join("CURRENT")).unwrap();
    let first = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(first.changed);
    let repository = state.join("repository.git");
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repository)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let document = registry::manifest(&source, None, registry_scope()).unwrap();
    let manifest: registry::PublishedManifest = serde_json::from_slice(&document.bytes).unwrap();
    assert_eq!(first.content_sha256, manifest.content_sha256);
    for file in &manifest.files {
        let bytes = git(&["show", &format!("{}:{}", first.commit, file.name)]);
        assert_eq!(registry::digest(&bytes), file.sha256);
    }
    let names = String::from_utf8(git(&["ls-tree", "--name-only", "HEAD"])).unwrap();
    assert_eq!(names.lines().count(), manifest.files.len() + 1);
    let metadata: Value =
        serde_json::from_slice(&git(&["show", "HEAD:sirius-publication.json"])).unwrap();
    assert!(metadata.get("snapshot").is_none());
    assert_eq!(metadata["content_sha256"], first.content_sha256);
    // The subject is unchanged; a second paragraph is a real Git trailer.
    assert_eq!(
        master_git_message(&repository, &first.commit),
        (
            format!(
                "Sirius Master jp {}\n\nSirius-Content-SHA256: {}\n",
                manifest.version, first.content_sha256
            ),
            first.content_sha256.clone()
        )
    );
    let (mut manifest, decoder, _) = master_fixture();
    master::import_directory(&input, &source, &decoder).unwrap();
    let repeated = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(!repeated.changed);
    assert_eq!(repeated.commit, first.commit);
    assert_eq!(
        String::from_utf8(git(&["rev-list", "--count", "HEAD"]))
            .unwrap()
            .trim(),
        "1"
    );
    manifest.version = "git-next".into();
    std::fs::write(
        input.join("MasterManifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    master::import_directory(&input, &source, &decoder).unwrap();
    let next = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(next.changed);
    assert_ne!(next.content_sha256, first.content_sha256);
    assert_eq!(
        String::from_utf8(git(&["rev-parse", "HEAD^"]))
            .unwrap()
            .trim(),
        first.commit
    );
    assert_eq!(
        master_git_message(&repository, &next.commit),
        (
            format!(
                "Sirius Master jp git-next\n\nSirius-Content-SHA256: {}\n",
                next.content_sha256
            ),
            next.content_sha256.clone()
        )
    );
    let current = std::fs::read(source.join("CURRENT")).unwrap();
    assert_ne!(current, before);
    let snapshot = String::from_utf8(current.clone()).unwrap();
    std::fs::write(source.join(snapshot).join("MasterFixture.json"), b"{}").unwrap();
    assert!(master_git::commit(&source, &state, registry_scope())
        .await
        .is_err());
    assert_eq!(
        String::from_utf8(git(&["rev-parse", "HEAD"]))
            .unwrap()
            .trim(),
        next.commit
    );
    assert_eq!(std::fs::read(source.join("CURRENT")).unwrap(), current);
    let mut wrong_scope = registry_scope();
    wrong_scope.environment = "review".into();
    assert!(matches!(
        master_git::commit(&source, &state, wrong_scope).await,
        Err(master_git::Error::Ownership)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_refuses_unowned_locked_and_linked_destinations() {
    use crate::master_git;
    let (_root, _, source, _) = registry_fixture();
    let root = tempfile::tempdir().unwrap();
    let occupied = root.path().join("occupied");
    std::fs::create_dir(&occupied).unwrap();
    std::fs::write(occupied.join("keep"), b"user-data").unwrap();
    assert!(matches!(
        master_git::commit(&source, &occupied, registry_scope()).await,
        Err(master_git::Error::Ownership)
    ));
    assert_eq!(std::fs::read(occupied.join("keep")).unwrap(), b"user-data");
    let state = root.path().join("owned");
    master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    let owner = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(state.join("owner.lock"))
        .unwrap();
    owner.try_lock().unwrap();
    assert!(matches!(
        master_git::commit(&source, &state, registry_scope()).await,
        Err(master_git::Error::Locked)
    ));
    // Unlock explicitly, as `file_lock::Exclusive` does: a concurrent test forking a Git child
    // shares this open file description until exec, and closing alone would leave it locked.
    owner.unlock().unwrap();
    drop(owner);
    let linked = root.path().join("linked");
    std::os::unix::fs::symlink(&state, &linked).unwrap();
    assert!(matches!(
        master_git::commit(&source, &linked, registry_scope()).await,
        Err(master_git::Error::Ownership)
    ));
    std::fs::rename(
        state.join("repository.git"),
        root.path().join("outside.git"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        root.path().join("outside.git"),
        state.join("repository.git"),
    )
    .unwrap();
    let result = master_git::commit(&source, &state, registry_scope()).await;
    assert!(
        matches!(result, Err(master_git::Error::Ownership)),
        "{:?}",
        result.err()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn master_git_trailer_is_not_added_to_reused_pre_1_3_commits() {
    use crate::master_git;
    let (root, _, source, _) = registry_fixture();
    let state = root.path().join("git-state");
    let repository = state.join("repository.git");
    let first = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(first.changed);
    // A 1.2.x publication of the same tree: subject only, no trailer.
    let subject = git_output(&repository, &["log", "-1", "--format=%s", &first.commit]).unwrap();
    let legacy = adopt_fixture_commit(
        &repository,
        "master-data",
        &adopt_tree_entries(&repository, &first.commit),
        None,
        subject.trim(),
    );
    assert_ne!(legacy, first.commit);
    assert_eq!(
        master_git_message(&repository, &legacy),
        (format!("{}\n", subject.trim()), String::new())
    );
    let reused = master_git::commit(&source, &state, registry_scope())
        .await
        .unwrap();
    assert!(!reused.changed);
    assert_eq!(reused.commit, legacy);
    assert_eq!(reused.content_sha256, first.content_sha256);
    assert_eq!(
        git_output(&repository, &["rev-parse", "refs/heads/master-data"])
            .unwrap()
            .trim(),
        legacy
    );
    assert_eq!(
        git_output(&repository, &["rev-list", "--count", "master-data"])
            .unwrap()
            .trim(),
        "1"
    );
    assert_eq!(master_git_message(&repository, &legacy).1, "");
}

#[tokio::test]
async fn legacy_hk_receipts_and_git_state_are_read_as_hk_and_never_written_back() {
    use crate::{master, master_git, master_registry as registry, region::Region};
    let (_fixture_root, input, _, _) = registry_fixture();
    let (_, decoder, _) = master_fixture();
    let root = tempfile::tempdir().unwrap();
    let directory = root.path().join("hk");
    master::import_directory_for_region(
        &input,
        &directory,
        &decoder,
        Some("1.0.0.104"),
        Region::Hk,
    )
    .unwrap();
    let state = root.path().join("git");
    master_git::commit(&directory, &state, global_scope(Region::Hk))
        .await
        .unwrap();
    let before = registry::manifest(&directory, None, global_scope(Region::Hk)).unwrap();
    // Rewrite the receipt and the Git ownership marker as a pre-1.2.1 build recorded them.
    let snapshot = std::fs::read_to_string(directory.join("CURRENT")).unwrap();
    let receipt_path = directory.join(&snapshot).join("receipt.json");
    let mut receipt: Value =
        serde_json::from_slice(&std::fs::read(&receipt_path).unwrap()).unwrap();
    assert_eq!(receipt["region"], "hk");
    receipt["region"] = json!("tw");
    std::fs::write(&receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let marker = state.join("sirius-git.json");
    let mut owner: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(owner["scope"]["region"], "hk");
    owner["scope"]["region"] = json!("tw");
    std::fs::write(&marker, serde_json::to_vec(&owner).unwrap()).unwrap();
    // Reads treat the legacy receipt as hk, with an unchanged identity.
    let after = registry::manifest(&directory, None, global_scope(Region::Hk)).unwrap();
    assert_eq!(before.bytes, after.bytes);
    assert!(!String::from_utf8(after.bytes).unwrap().contains("\"tw\""));
    assert!(registry::manifest(&directory, None, registry_scope()).is_err());
    let status = master::read_current_in(&directory, None, Region::Hk).unwrap();
    let status: Value = serde_json::from_slice(&status.bytes).unwrap();
    assert_eq!(status["region"], "hk");
    assert!(master::read_current_in(&directory, None, Region::Jp).is_err());
    // A new installation into the directory records hk; the legacy one is left as it was.
    let next = master::import_directory_for_region(
        &input,
        &directory,
        &decoder,
        Some("1.0.0.105"),
        Region::Hk,
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&next).unwrap()["region"], "hk");
    // Git state recorded with the alias is accepted and its marker rewritten to hk.
    let published = master_git::commit(&directory, &state, global_scope(Region::Hk))
        .await
        .unwrap();
    let owner: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(owner["scope"]["region"], "hk");
    assert!(!serde_json::to_string(&published)
        .unwrap()
        .contains("\"tw\""));
    assert_eq!(
        git_output(
            &state.join("repository.git"),
            &["log", "--format=%s", "master-data"]
        )
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .split(' ')
        .nth(2),
        Some("hk")
    );
    // Another region's Git state is still refused.
    owner_marker_region(&marker, "en");
    assert!(
        master_git::commit(&directory, &state, global_scope(Region::Hk))
            .await
            .is_err()
    );
}

fn owner_marker_region(marker: &std::path::Path, region: &str) {
    let mut owner: Value = serde_json::from_slice(&std::fs::read(marker).unwrap()).unwrap();
    owner["scope"]["region"] = json!(region);
    std::fs::write(marker, serde_json::to_vec(&owner).unwrap()).unwrap();
}
