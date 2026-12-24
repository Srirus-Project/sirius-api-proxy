//! Bounded administrative commands processed by the outbox's sole owner, and the worker status
//! it publishes without going through that queue.

pub(crate) mod command;
mod status;

/// For tests that own a ledger without a worker.
#[cfg(any(test, feature = "test-support"))]
pub use command::{channel, handle};
pub(crate) use status::{summarize, SHUTDOWN};
pub use status::{DispatchStatus, ObservationStatus, ReconcileStatus};

pub use crate::progress::{EntryCounts, Progress};
use crate::{
    names::canonical_uuid,
    outbox::{self, valid_key, Entry, Outbox},
};
use command::Command;
use std::ops::Bound;
use tokio::sync::{mpsc, watch};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid asset dispatch key, job ID or page")]
    Invalid,
    #[error("unknown asset dispatch key")]
    NotFound,
    #[error("the state of the asset dispatch entry does not allow this")]
    Conflict,
    /// The worker is busy, its queue is full, it has stopped, or it could not read or write its state.
    #[error("the asset dispatch worker cannot answer")]
    Unavailable,
}
impl From<outbox::Error> for Error {
    fn from(error: outbox::Error) -> Self {
        match error {
            outbox::Error::Invalid => Self::Conflict,
            outbox::Error::Locked | outbox::Error::Storage | outbox::Error::Full => {
                Self::Unavailable
            }
        }
    }
}
/// A live view of the working ledger, sorted by key.
pub struct Page {
    /// Of the whole working ledger.
    pub total: usize,
    pub entries: Vec<(String, Entry)>,
    /// The key after which the next page begins.
    pub next_after: Option<String>,
}
pub struct Found {
    /// Whether the entry is in the archive and no longer in the working ledger.
    pub archived: bool,
    pub entry: Entry,
}
/// The access of operators to a running worker.
#[derive(Clone)]
pub struct Control {
    sender: mpsc::Sender<Command>,
    status: watch::Receiver<DispatchStatus>,
}
impl Control {
    /// Never queued: readable while a reconciliation holds the worker and after the worker has
    /// stopped. A dropped sender without a final status means the task exited.
    pub fn status(&self) -> DispatchStatus {
        let exited = self.status.has_changed().is_err();
        let mut status = self.status.borrow().clone();
        if exited && status.status != "stopped" {
            status.stop("exited");
        }
        status
    }
    /// At most `limit` entries (1 to 200) behind the key `after`.
    pub async fn page(&self, limit: usize, after: Option<String>) -> Result<Page, Error> {
        if !(1..=200).contains(&limit) || after.as_deref().is_some_and(|key| !valid_key(key)) {
            return Err(Error::Invalid);
        }
        self.call(move |outbox| Ok(page(outbox, limit, after)))
            .await
    }
    /// An entry of the working ledger or of the archive.
    pub async fn entry(&self, key: String) -> Result<Found, Error> {
        if !valid_key(&key) {
            return Err(Error::Invalid);
        }
        self.call(move |outbox| {
            if let Some(entry) = outbox.entries().get(&key) {
                return Ok(Found {
                    archived: false,
                    entry: entry.clone(),
                });
            }
            match outbox.archived(&key) {
                Ok(Some(entry)) => Ok(Found {
                    archived: true,
                    entry,
                }),
                Ok(None) => Err(Error::NotFound),
                Err(_) => Err(Error::Unavailable),
            }
        })
        .await
    }
    /// See [`Outbox::archive_completed`].
    pub async fn archive(&self, key: String, job_id: String) -> Result<Entry, Error> {
        if !valid_key(&key) || !canonical_uuid(&job_id) {
            return Err(Error::Invalid);
        }
        self.call(move |outbox| Ok(outbox.archive_completed(&key, &job_id)?))
            .await
    }
    /// See [`Outbox::adopt`].
    pub async fn adopt(&self, key: String, job_id: String) -> Result<Entry, Error> {
        if !valid_key(&key) || !canonical_uuid(&job_id) {
            return Err(Error::Invalid);
        }
        self.call(move |outbox| {
            if !outbox.entries().contains_key(&key) {
                return Err(Error::NotFound);
            }
            outbox.adopt(&key, &job_id)?;
            Ok(outbox.entries()[&key].clone())
        })
        .await
    }
}
fn page(outbox: &Outbox, limit: usize, after: Option<String>) -> Page {
    let start = after.map_or(Bound::Unbounded, Bound::Excluded);
    let mut selected = outbox.entries().range((start, Bound::Unbounded));
    let entries: Vec<_> = selected
        .by_ref()
        .take(limit)
        .map(|(key, entry)| (key.clone(), entry.clone()))
        .collect();
    let more = selected.next().is_some();
    let next_after = entries.last().filter(|_| more).map(|(key, _)| key.clone());
    Page {
        total: outbox.entries().len(),
        entries,
        next_after,
    }
}
