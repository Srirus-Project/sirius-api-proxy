//! What a registry serves: the publications of one scope, read from a directory of snapshots or from
//! the database mirror.
use crate::config::Backend;
use serde_json::{json, Value};
use sirius_core::{
    digest::{digest, hash_valid},
    error::AppError,
    names::safe_component,
    problems::ConfigProblem,
    scope::Scope,
};
use sirius_master::{
    admission::Admission,
    history::{history_page, manifest_by_hash, valid_history_cursor},
    published::{self, Document, PublishedManifest},
};
use sirius_master_db::Reader;
use sirius_master_http::{errors, store};
use std::path::PathBuf;

/// One publication, by what a path names.
pub(crate) enum Selection {
    Current,
    Snapshot(String),
    Hash(String),
}
/// One table of one publication, by names that can exist.
pub(crate) struct PinnedTable {
    snapshot: String,
    name: String,
    sha256: String,
}
impl PinnedTable {
    pub(crate) fn new(snapshot: String, name: String, sha256: String) -> Result<Self, AppError> {
        if !valid_history_cursor(&snapshot) || !safe_component(&name) || !hash_valid(&sha256) {
            return Err(AppError::InvalidRequest);
        }
        Ok(Self {
            snapshot,
            name,
            sha256,
        })
    }
}

pub(crate) struct Source {
    scope: Scope,
    store: Store,
}
enum Store {
    Files(PathBuf),
    Postgres(Box<Reader>),
}
impl Source {
    pub(crate) fn new(backend: &Backend, scope: Scope) -> Result<Self, AppError> {
        let store = match backend {
            Backend::Files { directory } => Store::Files(directory.clone()),
            Backend::Postgres { connection } => {
                let reader = Reader::new(connection);
                Store::Postgres(Box::new(reader.map_err(|error| {
                    ConfigProblem::new("backend.connection", error.to_string())
                })?))
            }
        };
        Ok(Self { scope, store })
    }
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }
    pub(crate) async fn manifest(&self, selection: Selection) -> Result<Document, AppError> {
        if match &selection {
            Selection::Hash(h) => !hash_valid(h),
            Selection::Snapshot(s) => !valid_history_cursor(s),
            Selection::Current => false,
        } {
            return Err(AppError::InvalidRequest);
        }
        match &self.store {
            Store::Files(root) => {
                let root = root.clone();
                let scope = self.scope.clone();
                store::read(None, move || match selection {
                    Selection::Current => published::manifest(&root, None, scope),
                    Selection::Snapshot(id) => published::manifest(&root, Some(&id), scope),
                    Selection::Hash(hash) => manifest_by_hash(&root, scope, &hash),
                })
                .await
            }
            Store::Postgres(reader) => {
                let hash = match selection {
                    Selection::Current => None,
                    Selection::Hash(hash) => Some(hash),
                    Selection::Snapshot(id) => Some(content_hash(&id)?.to_owned()),
                };
                let document = reader
                    .document(&self.scope, hash.as_deref(), None)
                    .await
                    .map_err(errors::database)?;
                with_stable_snapshot(document)
            }
        }
    }
    /// `hold` keeps a table admission until the read finishes, even if the caller is cancelled.
    pub(crate) async fn table(
        &self,
        table: PinnedTable,
        hold: Option<Admission>,
    ) -> Result<Document, AppError> {
        let PinnedTable {
            snapshot,
            name,
            sha256,
        } = table;
        match &self.store {
            Store::Files(root) => {
                let root = root.clone();
                let region = self.scope.region;
                store::read(hold, move || {
                    published::table(&root, region, &snapshot, &name, &sha256)
                })
                .await
            }
            Store::Postgres(reader) => {
                let hash = content_hash(&snapshot)?;
                let document = reader
                    .document(&self.scope, Some(hash), Some(&name))
                    .await
                    .map_err(errors::database)?;
                if digest(&document.bytes) != sha256 {
                    return Err(AppError::NotFound);
                }
                Ok(document)
            }
        }
    }
    /// One page with the name of the backend, because a cursor of one means nothing to the other.
    pub(crate) async fn history(
        &self,
        limit: usize,
        before: Option<String>,
    ) -> Result<Value, AppError> {
        match &self.store {
            Store::Files(root) => {
                if before.as_deref().is_some_and(|v| !valid_history_cursor(v)) {
                    return Err(AppError::InvalidRequest);
                }
                let root = root.clone();
                let scope = self.scope.clone();
                let page = store::read(None, move || {
                    history_page(&root, scope, limit, before.as_deref())
                })
                .await?;
                Ok(json!({"backend":"files","history":page}))
            }
            Store::Postgres(reader) => {
                let before = before
                    .map(|v| v.parse::<i64>().map_err(|_| AppError::InvalidRequest))
                    .transpose()?;
                let page = reader
                    .history(&self.scope, limit, before)
                    .await
                    .map_err(errors::database)?;
                Ok(json!({"backend":"postgres","history":page}))
            }
        }
    }
}

// Stable virtual IDs make the standard snapshot/table contract of the database independent of local
// writer UUIDs and subsequent retention/republication.
fn content_hash(snapshot: &str) -> Result<&str, AppError> {
    snapshot
        .strip_prefix("master-")
        .filter(|h| hash_valid(h))
        .ok_or(AppError::InvalidRequest)
}
fn with_stable_snapshot(mut document: Document) -> Result<Document, AppError> {
    let mut manifest: PublishedManifest =
        serde_json::from_slice(&document.bytes).map_err(|_| AppError::MasterUnavailable)?;
    manifest.snapshot = format!("master-{}", manifest.content_sha256);
    document.bytes = serde_json::to_vec(&manifest).map_err(|_| AppError::MasterUnavailable)?;
    document.etag = format!("\"{}\"", digest(&document.bytes));
    Ok(document)
}
