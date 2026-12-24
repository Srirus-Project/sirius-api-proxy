//! Removal of old snapshots.
use crate::{
    chain::{publication, retention_boundary, write_retention},
    error::MasterError,
    snapshot::snapshot_directory,
    store::{predecessor, WriterLock},
};
use serde::Deserialize;
use sirius_core::{
    files::sync_directory,
    problems::{collect, Problems},
};
use std::{collections::BTreeSet, fs, path::Path};

/// Optional file snapshot retention. The newest `keep_snapshots` installations along the
/// committed publication chain are kept (an identical reimport counts as its own
/// installation); older chain entries are removed. Absent keeps every snapshot.
#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retention {
    pub keep_snapshots: usize,
}
impl Retention {
    /// At least 2: the snapshot CURRENT just replaced stays readable for pinned readers.
    /// At most the committed history walk limit, so migration still reads the whole window.
    pub fn valid(&self) -> bool {
        collect(|problems| self.check(problems)).is_ok()
    }
    /// Reports what [`Self::valid`] refuses.
    pub fn check(&self, problems: &mut Problems) {
        problems.range("keep_snapshots", self.keep_snapshots, 2..=10_000);
    }
}

/// Snapshots removed by one retention pass at most. A larger backlog converges over later
/// passes, oldest first, so every remaining candidate stays reachable from the boundary.
const MAX_PRUNED_PER_PASS: usize = 64;

/// Remove committed snapshots older than the newest `keep` along CURRENT's chain. Only the
/// writer may prune; the directory is never scanned, so staging, download, orphan and
/// legacy directories (and other chains) are left alone.
pub(crate) fn prune(writer: &WriterLock, root: &Path, keep: usize) -> Result<usize, MasterError> {
    prune_within(writer, root, keep, MAX_PRUNED_PER_PASS)
}

pub(crate) fn prune_within(
    _writer: &WriterLock,
    root: &Path,
    keep: usize,
    budget: usize,
) -> Result<usize, MasterError> {
    if !(Retention {
        keep_snapshots: keep,
    })
    .valid()
    {
        return Err(MasterError::Limit);
    }
    let Some(head) = predecessor(root)? else {
        return Ok(0);
    };
    let old = retention_boundary(root)?;
    let mut visited = BTreeSet::new();
    let mut next = Some(head);
    let mut kept = 0;
    // The boundary is the keep-th installation, or an earlier recorded one: raising keep
    // never moves the boundary back to snapshots readers were already told are gone.
    let (boundary, mut next) = loop {
        let Some(snapshot) = next.take() else {
            return Ok(0);
        };
        if !visited.insert(snapshot.clone()) {
            return Err(MasterError::Format);
        }
        let directory = snapshot_directory(root, &snapshot)?;
        // A legacy snapshot inside the window has no recorded predecessor to prune.
        let Some(record) = publication(&directory, &snapshot, &visited)? else {
            return Ok(0);
        };
        kept += 1;
        if kept == keep || old.as_deref() == Some(snapshot.as_str()) {
            break (snapshot, record.previous_snapshot);
        }
        next = record.previous_snapshot;
    };
    let mut candidates = Vec::new();
    while let Some(snapshot) = next.take() {
        if candidates.len() == 10_000 {
            return Err(MasterError::Limit);
        }
        if !visited.insert(snapshot.clone()) {
            return Err(MasterError::Format);
        }
        let directory = match snapshot_directory(root, &snapshot) {
            Ok(directory) => directory,
            // Removed by an earlier pass, which deletes oldest first.
            Err(MasterError::NotFound) => break,
            Err(e) => return Err(e),
        };
        match publication(&directory, &snapshot, &visited)? {
            Some(record) => {
                next = record.previous_snapshot;
                candidates.push(snapshot);
            }
            // Legacy snapshots have no recorded chronology and are never removed.
            None => break,
        }
    }
    if candidates.is_empty() {
        return Ok(0);
    }
    // The boundary is durable before anything disappears, so readers stop there first.
    if old.as_deref() != Some(boundary.as_str()) {
        write_retention(root, &boundary)?;
    }
    let mut pruned = 0;
    for snapshot in candidates.iter().rev().take(budget) {
        // Rename first: the snapshot leaves its canonical path atomically. A failure (for
        // example an open handle on Windows) stops the pass with the rest still contiguous.
        let trash = root.join(format!(".master-pruned-{}", uuid::Uuid::new_v4().simple()));
        fs::rename(root.join(snapshot), &trash)?;
        sync_directory(root)?;
        if fs::remove_dir_all(&trash).is_err() {
            tracing::warn!(
                error_code = "master_retention_cleanup_failed",
                "Pruned Master snapshot left unreachable; it is safe to delete by hand"
            );
        }
        pruned += 1;
    }
    Ok(pruned)
}

/// Apply configured retention after a pass's result is settled. Never fails that pass: a
/// busy writer skips this cycle, and a failed pass keeps what it did not remove. The
/// blocking worker owns the lock, so cancelling the caller never releases it mid-pass.
pub async fn retain(output: &Path, retention: Option<Retention>) -> Option<usize> {
    let keep = retention?.keep_snapshots;
    let writer = match WriterLock::acquire(output) {
        Ok(writer) => writer,
        Err(MasterError::Busy) => {
            tracing::debug!("Master snapshot retention skipped; another writer is active");
            return None;
        }
        Err(_) => {
            tracing::warn!(
                error_code = "master_retention_failed",
                "Master snapshot retention failed; snapshots retained"
            );
            return None;
        }
    };
    let output = output.to_owned();
    // The log of the other thread names the worker as well.
    let context = tracing::Span::current();
    let work = move || context.in_scope(|| prune(&writer, &output, keep));
    match tokio::task::spawn_blocking(work).await {
        Ok(Ok(pruned)) => Some(pruned),
        _ => {
            tracing::warn!(
                error_code = "master_retention_failed",
                "Master snapshot retention failed; snapshots retained"
            );
            None
        }
    }
}
