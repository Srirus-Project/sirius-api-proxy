//! What crosses the network: the head of the remote branch, a fetch to compare it, and the push.
use crate::{
    error::Error,
    remote::Remote,
    repository::{oid, Repository},
};
use std::ffi::OsString;

/// Where a fetched remote branch is kept while its history is compared.
const REMOTE_CHECK: &str = "refs/sirius/remote-check";

async fn network(
    repository: &Repository,
    remote: &Remote,
    args: Vec<OsString>,
) -> Result<Vec<u8>, Error> {
    let mut all = remote.options();
    all.extend(args);
    repository.git(all).await
}
/// The commit of the remote branch.
pub(crate) async fn remote_head(
    repository: &Repository,
    remote: &Remote,
) -> Result<Option<String>, Error> {
    let args = vec![
        "ls-remote".into(),
        "--refs".into(),
        remote.url.clone().into(),
        repository.reference().into(),
    ];
    let bytes = network(repository, remote, args).await?;
    let text = String::from_utf8(bytes).map_err(|_| Error::Git)?;
    if text.is_empty() {
        return Ok(None);
    }
    let lines: Vec<_> = text.lines().collect();
    if lines.len() != 1 {
        return Err(Error::Git);
    }
    let (hash, reference) = lines[0].split_once('\t').ok_or(Error::Git)?;
    if reference != repository.reference() {
        return Err(Error::Git);
    }
    Ok(Some(oid(hash.as_bytes().to_vec())?))
}
/// Requires that a push of a successor of `parent` only adds commits to the remote branch, and
/// answers the commit of that branch as it was just read.
pub(crate) async fn check(
    repository: &Repository,
    remote: &Remote,
    parent: Option<&str>,
) -> Result<Option<String>, Error> {
    let Some(head) = remote_head(repository, remote).await? else {
        return Ok(None);
    };
    let parent = parent.ok_or(Error::RemoteChanged)?;
    if head != parent {
        fetch(repository, remote, &head).await?;
        if !repository.is_ancestor(&head, parent).await {
            return Err(Error::RemoteChanged);
        }
    }
    Ok(Some(head))
}
/// Fetch the remote branch into `refs/sirius/remote-check` and require it to be `head`.
pub(crate) async fn fetch(
    repository: &Repository,
    remote: &Remote,
    head: &str,
) -> Result<(), Error> {
    let args = vec![
        "fetch".into(),
        "--no-tags".into(),
        "--no-write-fetch-head".into(),
        remote.url.clone().into(),
        format!("+{}:{REMOTE_CHECK}", repository.reference()).into(),
    ];
    network(repository, remote, args).await?;
    if repository.resolve(REMOTE_CHECK).await? != head {
        return Err(Error::RemoteChanged);
    }
    Ok(())
}
/// Pushes `commit` to the remote branch and reads it back.
pub(crate) async fn push(
    repository: &Repository,
    remote: &Remote,
    commit: &str,
) -> Result<(), Error> {
    let args = vec![
        "push".into(),
        "--porcelain".into(),
        remote.url.clone().into(),
        format!("{commit}:{}", repository.reference()).into(),
    ];
    network(repository, remote, args).await?;
    if remote_head(repository, remote).await?.as_deref() != Some(commit) {
        return Err(Error::RemoteChanged);
    }
    Ok(())
}
