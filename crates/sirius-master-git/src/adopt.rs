//! Adoption of a remote branch as local state.
use crate::{
    error::Error,
    layout::{version_document, Layout, PUBLICATION_FILE, SUBJECT, VERSION_FILE},
    options::Options,
    policy::CommitPolicy,
    remote::Remote,
    repository::{is_oid, Repository},
    state::{replace_deprecated_region, StateDirectory},
    transfer,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sirius_core::{names::safe_version, region::Region, scope::Scope};
use std::{collections::BTreeMap, path::Path};

/// First-parent commits inspected for a Sirius publication before refusing.
const ADOPT_DEPTH: usize = 64;
/// The manifest table limit plus one metadata file.
const ADOPT_TREE_ENTRIES: usize = 4096 + 1;
/// Metadata lists up to 4096 tables twice (files and source manifest).
const MAX_PUBLICATION_FILE: usize = 4 * 1024 * 1024;
const MAX_VERSION_FILE: usize = 1024 * 1024;

/// Outcome of [`adopt_with_options`]: commit ids and a Master version only, never a path or URL.
#[derive(Clone, Serialize)]
pub struct Adoption {
    /// Local branch commit after the call.
    pub commit: String,
    pub previous: Option<String>,
    pub adopted: bool,
    /// Newest recognized Sirius publication in the adopted first-parent history.
    pub publication: Option<String>,
    pub version: Option<String>,
}
/// Adopt the remote branch as local managed state, for a lost state directory or a remote
/// that gained non-Sirius commits. The local branch is fast-forwarded (compare-and-swap)
/// only when it is missing or an ancestor of the remote, and only when the newest
/// `Sirius Master` commit within 64 first-parent commits is a publication of
/// this scope in the configured layout. Never pushes, never reads a Master directory and
/// never rewrites a commit; the next publication fast-forwards from the adopted head.
pub async fn adopt_with_options(
    destination: &Path,
    scope: Scope,
    remote: &Remote,
    options: &Options,
) -> Result<Adoption, Error> {
    remote.validate()?;
    options.validate()?;
    if !cfg!(any(unix, windows)) {
        return Err(Error::Git);
    }
    let state = {
        let (destination, scope) = (destination.to_owned(), scope.clone());
        tokio::task::spawn_blocking(move || StateDirectory::own(&destination, &scope))
            .await
            .map_err(|_| Error::Snapshot)??
    };
    let repository = Repository::open(state, options, CommitPolicy::default()).await?;
    let local = repository.head().await?;
    let head = transfer::remote_head(&repository, remote)
        .await?
        .ok_or(Error::NotAdoptable)?;
    let unchanged = |commit: String| Adoption {
        commit,
        previous: local.clone(),
        adopted: false,
        publication: None,
        version: None,
    };
    if local.as_deref() == Some(head.as_str()) {
        return Ok(unchanged(head));
    }
    transfer::fetch(&repository, remote, &head).await?;
    if let Some(local) = &local {
        // A remote behind the local branch is advanced by the next ordinary push.
        if repository.is_ancestor(&head, local).await {
            return Ok(unchanged(local.clone()));
        }
        if !repository.is_ancestor(local, &head).await {
            return Err(Error::RemoteChanged);
        }
    }
    let publication = Publication::newest(&repository, &head).await?;
    publication
        .check(&repository, &scope, options.layout)
        .await?;
    repository.advance(&head, local.as_deref()).await?;
    Ok(Adoption {
        commit: head,
        previous: local,
        adopted: true,
        publication: Some(publication.commit),
        version: Some(publication.version),
    })
}

/// A commit whose subject is `Sirius Master <region> <version>`.
struct Publication {
    commit: String,
    region: String,
    version: String,
}
impl Publication {
    /// The newest one in the first-parent history of `head`. Older commits are never consulted
    /// once a Sirius subject is found.
    async fn newest(repository: &Repository, head: &str) -> Result<Self, Error> {
        let log = repository
            .git(vec![
                "rev-list".into(),
                "--first-parent".into(),
                format!("--max-count={ADOPT_DEPTH}").into(),
                "--format=%H%x09%s".into(),
                head.into(),
            ])
            .await?;
        let log = String::from_utf8_lossy(&log);
        for line in log.lines() {
            // Without --no-commit-header (Git 2.33+) each entry is preceded by `commit <oid>`.
            if line.strip_prefix("commit ").is_some_and(is_oid) {
                continue;
            }
            let (commit, subject) = line.split_once('\t').ok_or(Error::Git)?;
            if !is_oid(commit) {
                return Err(Error::Git);
            }
            if let Some(rest) = subject.strip_prefix(SUBJECT) {
                let (region, version) = rest.split_once(' ').ok_or(Error::NotAdoptable)?;
                return Ok(Self {
                    commit: commit.to_owned(),
                    region: region.to_owned(),
                    version: version.to_owned(),
                });
            }
        }
        Err(Error::NotAdoptable)
    }
    /// Requires the tree to be exactly a publication of `scope` in `layout`.
    async fn check(
        &self,
        repository: &Repository,
        scope: &Scope,
        layout: Layout,
    ) -> Result<(), Error> {
        if Region::from_recorded_name(&self.region) != Some(scope.region)
            || !safe_version(&self.version)
        {
            return Err(Error::NotAdoptable);
        }
        let mut files = files(repository, &self.commit).await?;
        match layout {
            Layout::Native => {
                if files.contains_key(VERSION_FILE) {
                    return Err(Error::NotAdoptable);
                }
                let metadata = files.remove(PUBLICATION_FILE).ok_or(Error::NotAdoptable)?;
                let metadata = repository.blob(&metadata, MAX_PUBLICATION_FILE).await?;
                self.check_native(&metadata, scope, files.keys())
            }
            Layout::IndentedRoot => {
                if files.contains_key(PUBLICATION_FILE) {
                    return Err(Error::NotAdoptable);
                }
                let metadata = files.get(VERSION_FILE).ok_or(Error::NotAdoptable)?;
                let metadata = repository.blob(metadata, MAX_VERSION_FILE).await?;
                self.check_indented(&metadata)
            }
        }
    }
    /// `metadata` must record this version of `scope` with exactly the `tables` of the tree.
    fn check_native<'a>(
        &self,
        metadata: &[u8],
        scope: &Scope,
        tables: impl Iterator<Item = &'a String>,
    ) -> Result<(), Error> {
        #[derive(Deserialize)]
        struct Recorded {
            scope: Value,
            version: String,
            files: Vec<RecordedFile>,
        }
        #[derive(Deserialize)]
        struct RecordedFile {
            name: String,
        }
        let mut recorded: Recorded =
            serde_json::from_slice(metadata).map_err(|_| Error::NotAdoptable)?;
        replace_deprecated_region(&mut recorded.scope);
        let recorded_scope: Scope =
            serde_json::from_value(recorded.scope).map_err(|_| Error::NotAdoptable)?;
        let mut names: Vec<_> = recorded.files.iter().map(|f| &f.name).collect();
        names.sort_unstable();
        if recorded_scope != *scope
            || recorded.version != self.version
            || !names.into_iter().eq(tables)
        {
            return Err(Error::NotAdoptable);
        }
        Ok(())
    }
    /// `metadata` must be the document of this version, byte for byte.
    fn check_indented(&self, metadata: &[u8]) -> Result<(), Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields, rename_all = "camelCase")]
        struct Versions {
            data_version: String,
            asset_version: String,
        }
        let versions: Versions =
            serde_json::from_slice(metadata).map_err(|_| Error::NotAdoptable)?;
        if versions.data_version != self.version
            || metadata != version_document(&versions.data_version, &versions.asset_version)
        {
            return Err(Error::NotAdoptable);
        }
        Ok(())
    }
}
/// The files of `commit` with their blobs. Refuses directories, links, executables and every name
/// that no publication contains.
async fn files(repository: &Repository, commit: &str) -> Result<BTreeMap<String, String>, Error> {
    let listing = repository
        .git(vec!["ls-tree".into(), "-z".into(), commit.into()])
        .await?;
    let mut files = BTreeMap::new();
    for entry in listing.split(|b| *b == 0).filter(|e| !e.is_empty()) {
        let entry = std::str::from_utf8(entry).map_err(|_| Error::NotAdoptable)?;
        let (header, name) = entry.split_once('\t').ok_or(Error::NotAdoptable)?;
        let blob = header
            .strip_prefix("100644 blob ")
            .filter(|blob| is_oid(blob))
            .ok_or(Error::NotAdoptable)?;
        if files.len() >= ADOPT_TREE_ENTRIES
            || name.len() <= ".json".len()
            || !name.ends_with(".json")
            || name.starts_with('.')
            || name
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_control())
        {
            return Err(Error::NotAdoptable);
        }
        files.insert(name.to_owned(), blob.to_owned());
    }
    Ok(files)
}
