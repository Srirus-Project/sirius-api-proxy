//! The file `outbox.json`: every delivery that is not archived, with its state.
use super::{identity::Identity, Error};
use crate::names::canonical_uuid;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sirius_core::digest::hash_valid;
use std::{collections::BTreeMap, fs, io::Write, path::Path};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum State {
    Pending,
    /// Persisted before POST. A crash here leaves acceptance ambiguous.
    Sending {
        first_attempt_at: DateTime<Utc>,
    },
    Submitted {
        job_id: String,
    },
    Completed {
        job_id: String,
        catalog_sha256: String,
        publication_id: Option<String>,
    },
    /// Keep identity reserved; do not silently resubmit lost/pruned/failed work.
    Failed {
        job_id: Option<String>,
        /// A [`FailureCode`](crate::failure::FailureCode), or the code of another release.
        code: String,
    },
}
impl State {
    pub(super) fn valid(&self) -> bool {
        match self {
            State::Pending | State::Sending { .. } => true,
            State::Submitted { job_id } => canonical_uuid(job_id),
            State::Completed {
                job_id,
                catalog_sha256,
                publication_id,
            } => {
                canonical_uuid(job_id)
                    && hash_valid(catalog_sha256)
                    && publication_id.as_deref().is_none_or(canonical_uuid)
            }
            State::Failed { job_id, code } => {
                job_id.as_deref().is_none_or(canonical_uuid)
                    && !code.is_empty()
                    && code.len() <= 64
                    && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub identity: Identity,
    pub state: State,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ledger {
    schema_version: u8,
    /// The last entry of the batch that was selected last. It must name an entry.
    #[serde(default)]
    pub(super) reconciliation_cursor: Option<String>,
    pub(super) entries: BTreeMap<String, Entry>,
}
impl Ledger {
    /// The ledger of a state directory, or an empty one for a new directory.
    pub(super) fn read(directory: &Path, capacity: usize) -> Result<Self, Error> {
        let ledger: Self = match fs::read(directory.join("outbox.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                schema_version: 1,
                reconciliation_cursor: None,
                entries: BTreeMap::new(),
            },
            Err(_) => return Err(Error::Storage),
        };
        if ledger.schema_version != 1
            || ledger.entries.len() > capacity
            || ledger
                .reconciliation_cursor
                .as_ref()
                .is_some_and(|key| !ledger.entries.contains_key(key))
        {
            return Err(Error::Storage);
        }
        for (key, entry) in &ledger.entries {
            if entry.identity.key().map_err(|_| Error::Storage)? != *key || !entry.state.valid() {
                return Err(Error::Storage);
            }
        }
        Ok(ledger)
    }
    /// Replaces the file in one step.
    pub(super) fn write(&self, directory: &Path) -> Result<(), Error> {
        let bytes = serde_json::to_vec(self).map_err(|_| Error::Storage)?;
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| Error::Storage)?;
        file.write_all(&bytes).map_err(|_| Error::Storage)?;
        file.as_file().sync_all().map_err(|_| Error::Storage)?;
        file.persist(directory.join("outbox.json"))
            .map_err(|_| Error::Storage)?;
        Ok(())
    }
    /// Drops an entry, and the cursor with it when it points there.
    pub(super) fn remove(&mut self, key: &str) {
        self.entries.remove(key);
        if self.reconciliation_cursor.as_deref() == Some(key) {
            self.reconciliation_cursor = None;
        }
    }
    /// The keys of what still waits for the same delivery as `identity`, but is not worth a job any
    /// more. No updater has accepted a pending entry, so without them the ledger forgets nothing that
    /// has happened.
    pub(super) fn outdated_by(&self, identity: &Identity) -> Vec<String> {
        let entries = self.entries.iter();
        let outdated = entries.filter(|(_, entry)| {
            entry.state == State::Pending
                && entry.identity != *identity
                && entry.identity.same_delivery(identity)
        });
        outdated.map(|(key, _)| key.clone()).collect()
    }
}
