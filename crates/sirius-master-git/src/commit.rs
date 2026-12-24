//! Publication of the current snapshot as a commit, with or without a remote.
use crate::{
    error::Error,
    layout::{CONTENT_TRAILER, SUBJECT},
    options::Options,
    policy::CommitPolicy,
    remote::Remote,
    repository::{oid, Repository},
    staging::Staging,
    state::StateDirectory,
    transfer,
};
use serde::Serialize;
use sirius_core::scope::Scope;
use std::path::Path;

/// Files that one `hash-object` command gets, which bounds its command line.
const FILES_PER_COMMAND: usize = 64;

#[derive(Clone, Serialize)]
pub struct Receipt {
    pub commit: String,
    pub content_sha256: String,
    pub changed: bool,
    pub remote_verified: bool,
}
/// Publish a local bare Git commit only; a receipt is not a remote push acknowledgement.
pub async fn commit_with_options(
    source: &Path,
    destination: &Path,
    scope: Scope,
    policy: &CommitPolicy,
    options: &Options,
) -> Result<Receipt, Error> {
    publish(source, destination, scope, None, policy, options).await
}
/// Publish a commit and push it unless the remote branch is already there; the receipt says that the
/// commit was read from the remote.
pub async fn publish_with_options(
    source: &Path,
    destination: &Path,
    scope: Scope,
    remote: &Remote,
    policy: &CommitPolicy,
    options: &Options,
) -> Result<Receipt, Error> {
    remote.validate()?;
    publish(source, destination, scope, Some(remote), policy, options).await
}
async fn publish(
    source: &Path,
    destination: &Path,
    scope: Scope,
    remote: Option<&Remote>,
    policy: &CommitPolicy,
    options: &Options,
) -> Result<Receipt, Error> {
    policy.validate()?;
    options.validate()?;
    if !cfg!(any(unix, windows)) {
        return Err(Error::Git);
    }
    let (source, destination) = (source.to_owned(), destination.to_owned());
    let layout = options.layout;
    let prepare = move || -> Result<_, Error> {
        let state = StateDirectory::own(&destination, &scope)?;
        Ok((state, Staging::write(&source, scope, layout)?))
    };
    let (state, staging) = tokio::task::spawn_blocking(prepare)
        .await
        .map_err(|_| Error::Snapshot)??;
    let repository = Repository::open(state, options, policy.clone()).await?;
    let parent = repository.head().await?;
    let remote_head = match remote {
        Some(remote) => transfer::check(&repository, remote, parent.as_deref()).await?,
        None => None,
    };
    let tree = write_tree(&repository, &staging).await?;
    let unchanged = match &parent {
        Some(parent) => repository.resolve(&format!("{parent}^{{tree}}")).await? == tree,
        None => false,
    };
    let commit = match parent {
        Some(parent) if unchanged => parent,
        parent => {
            let signed = policy.signing.is_some();
            let commit =
                write_commit(&repository, &staging, tree, parent.as_deref(), signed).await?;
            repository.advance(&commit, parent.as_deref()).await?;
            commit
        }
    };
    if let Some(remote) = remote {
        // Only what this publication read itself is an acknowledgement. A remote without the branch
        // or behind this commit still gets the push.
        if remote_head.as_ref() != Some(&commit) {
            transfer::push(&repository, remote, &commit).await?;
        }
    }
    Ok(Receipt {
        commit,
        content_sha256: staging.manifest.content_sha256,
        changed: !unchanged,
        remote_verified: remote.is_some(),
    })
}
/// Stores the staged files and answers the tree that holds them.
async fn write_tree(repository: &Repository, staging: &Staging) -> Result<String, Error> {
    let mut tree = String::new();
    for names in staging.names.chunks(FILES_PER_COMMAND) {
        let mut args = vec![
            "hash-object".into(),
            "-w".into(),
            "--no-filters".into(),
            "--".into(),
        ];
        args.extend(
            names
                .iter()
                .map(|n| staging.directory.path().join(n).into_os_string()),
        );
        let hashes = repository.git(args).await?;
        let hashes = String::from_utf8(hashes).map_err(|_| Error::Git)?;
        if hashes.lines().count() != names.len() {
            return Err(Error::Git);
        }
        for (name, hash) in names.iter().zip(hashes.lines()) {
            let hash = oid(hash.as_bytes().to_vec())?;
            tree.push_str(&format!("100644 blob {hash}\t{name}\n"));
        }
    }
    let args = vec!["mktree".into()];
    oid(repository.git_with_input(args, tree.as_bytes()).await?)
}
async fn write_commit(
    repository: &Repository,
    staging: &Staging,
    tree: String,
    parent: Option<&str>,
    signed: bool,
) -> Result<String, Error> {
    let manifest = &staging.manifest;
    let region = manifest.scope.region.name();
    let mut args = vec![
        "commit-tree".into(),
        tree.into(),
        "-m".into(),
        format!("{SUBJECT}{region} {}", manifest.version).into(),
        // A second `-m` is a separate paragraph, so the subject stays unchanged.
        "-m".into(),
        format!("{CONTENT_TRAILER}: {}", manifest.content_sha256).into(),
    ];
    if let Some(parent) = parent {
        args.extend(["-p".into(), parent.into()]);
    }
    if signed {
        args.push("-S".into());
    }
    oid(repository.git(args).await?)
}
