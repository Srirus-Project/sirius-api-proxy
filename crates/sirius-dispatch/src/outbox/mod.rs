//! Single-owner durable dispatch identities. Network work must follow successful persistence.

mod archive;
mod identity;
mod ledger;

pub(crate) use identity::valid_key;
pub use identity::Identity;
pub use ledger::{Entry, State};

use crate::{failure::FailureCode, names::canonical_uuid};
use archive::Archive;
use ledger::Ledger;
use sirius_core::{digest::hash_valid, file_lock::Exclusive};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid asset dispatch identity or transition")]
    Invalid,
    #[error("asset dispatch state is already owned")]
    Locked,
    #[error("asset dispatch state could not be persisted or read")]
    Storage,
    #[error("asset dispatch history is full")]
    Full,
}
/// The state directory of one worker, or of one maintenance command while the service is stopped.
pub struct Outbox {
    directory: PathBuf,
    _owner: Exclusive,
    ledger: Ledger,
    capacity: usize,
}
impl Outbox {
    pub fn open(directory: &Path, capacity: usize) -> Result<Self, Error> {
        if !(1..=100_000).contains(&capacity) {
            return Err(Error::Invalid);
        }
        fs::create_dir_all(directory).map_err(|_| Error::Storage)?;
        let owner = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(directory.join("owner.lock"))
            .map_err(|_| Error::Storage)?;
        let owner = Exclusive::acquire(owner).map_err(|_| Error::Locked)?;
        let ledger = Ledger::read(directory, capacity)?;
        let mut result = Self {
            directory: directory.into(),
            _owner: owner,
            ledger,
            capacity,
        };
        result.commit(result.ledger.clone())?;
        Ok(result)
    }
    pub fn entries(&self) -> &BTreeMap<String, Entry> {
        &self.ledger.entries
    }
    /// Read one archived completion without loading unbounded history into the working ledger.
    pub fn archived(&self, key: &str) -> Result<Option<Entry>, Error> {
        Archive(&self.directory).read(key)
    }
    /// Archive only a confirmed completion; its permanent identity prevents replay after compaction.
    /// The archive is durable before the working ledger forgets the entry. Retry is idempotent.
    pub fn archive_completed(&mut self, key: &str, expected_job_id: &str) -> Result<Entry, Error> {
        if !canonical_uuid(expected_job_id) {
            return Err(Error::Invalid);
        }
        let archive = Archive(&self.directory);
        let archived = archive.read(key)?;
        let entry = self
            .ledger
            .entries
            .get(key)
            .cloned()
            .or_else(|| archived.clone())
            .ok_or(Error::Invalid)?;
        if !matches!(&entry.state, State::Completed {job_id, ..} if job_id == expected_job_id) {
            return Err(Error::Invalid);
        }
        if archived.as_ref().is_some_and(|old| old != &entry) {
            return Err(Error::Storage);
        }
        if archived.is_none() {
            archive.write(key, &entry)?;
        }
        // Also synchronize an existing archive on retry after interrupted persistence.
        archive.sync(key)?;
        if self.ledger.entries.contains_key(key) {
            let mut ledger = self.ledger.clone();
            ledger.remove(key);
            self.commit(ledger)?;
        }
        Ok(entry)
    }
    /// Rotate across nonterminal work. Persist selection before any network side effect so
    /// restarting cannot repeatedly favor the same blocked prefix of the ledger.
    pub(crate) fn next_batch(&mut self, limit: usize) -> Result<Vec<(String, Entry)>, Error> {
        if !(1..=256).contains(&limit) {
            return Err(Error::Invalid);
        }
        let cursor = self.ledger.reconciliation_cursor.as_ref();
        let after = self
            .ledger
            .entries
            .iter()
            .filter(|(key, _)| cursor.is_none_or(|cursor| *key > cursor));
        let before = self
            .ledger
            .entries
            .iter()
            .filter(|(key, _)| cursor.is_some_and(|cursor| *key <= cursor));
        let batch: Vec<_> = after
            .chain(before)
            .filter(|(_, entry)| {
                !matches!(entry.state, State::Completed { .. } | State::Failed { .. })
            })
            .take(limit)
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        if let Some((key, _)) = batch.last() {
            let mut ledger = self.ledger.clone();
            ledger.reconciliation_cursor = Some(key.clone());
            self.commit(ledger)?;
        }
        Ok(batch)
    }
    /// Notes what the game has now. Reobserving any known identity preserves its state, including
    /// terminal failures.
    ///
    /// In the same write leaves what still waits for the same delivery with another identity, also
    /// when the game has returned to a known one. Answers the keys that have left. Their identities
    /// are unknown again, so the game can return to them as well.
    pub(crate) fn record(&mut self, identity: Identity) -> Result<Vec<String>, Error> {
        let key = identity.key()?;
        let known = self.ledger.entries.contains_key(&key) || self.archived(&key)?.is_some();
        let outdated = self.ledger.outdated_by(&identity);
        if known && outdated.is_empty() {
            return Ok(outdated);
        }
        let mut ledger = self.ledger.clone();
        for key in &outdated {
            ledger.remove(key);
        }
        if !known {
            if ledger.entries.len() >= self.capacity {
                return Err(Error::Full);
            }
            let state = State::Pending;
            ledger.entries.insert(key, Entry { identity, state });
        }
        self.commit(ledger)?;
        Ok(outdated)
    }
    /// The key of an identity that the ledger knows from now on, for tests without a worker.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn observe(&mut self, identity: Identity) -> Result<String, Error> {
        let key = identity.key()?;
        self.record(identity)?;
        Ok(key)
    }
    /// Record possible network side effects before sending. Never reset this timestamp on retries.
    pub(crate) fn begin_send(&mut self, key: &str) -> Result<(), Error> {
        self.change(key, |state| match state {
            State::Pending => Ok(State::Sending {
                first_attempt_at: chrono::Utc::now(),
            }),
            State::Sending { .. } => Ok(state.clone()),
            _ => Err(Error::Invalid),
        })
    }
    /// The updater answered the POST with a definite refusal (busy): nothing was accepted, so the
    /// entry may be submitted again with the same Idempotency-Key.
    pub(crate) fn refused(&mut self, key: &str) -> Result<(), Error> {
        self.change(key, |state| match state {
            State::Sending { .. } => Ok(State::Pending),
            _ => Err(Error::Invalid),
        })
    }
    pub(crate) fn acknowledge(&mut self, key: &str, id: &str) -> Result<(), Error> {
        if !canonical_uuid(id) {
            return Err(Error::Invalid);
        }
        self.change(key, |state| match state {
            State::Sending { .. } => Ok(State::Submitted { job_id: id.into() }),
            State::Submitted { job_id } if job_id == id => Ok(state.clone()),
            _ => Err(Error::Invalid),
        })
    }
    /// Operator recovery only: adopt existing work, never create or claim completion.
    pub fn adopt(&mut self, key: &str, id: &str) -> Result<(), Error> {
        if !canonical_uuid(id) {
            return Err(Error::Invalid);
        }
        self.change(key, |state| match state {
            State::Sending { .. } => Ok(State::Submitted { job_id: id.into() }),
            State::Failed { job_id: None, code }
                if FailureCode::from_name(code).is_some_and(FailureCode::adoptable) =>
            {
                Ok(State::Submitted { job_id: id.into() })
            }
            State::Submitted { job_id } if job_id == id => Ok(state.clone()),
            _ => Err(Error::Invalid),
        })
    }
    pub(crate) fn complete(
        &mut self,
        key: &str,
        id: &str,
        catalog_sha256: &str,
        publication_id: Option<String>,
    ) -> Result<(), Error> {
        if !hash_valid(catalog_sha256)
            || publication_id
                .as_deref()
                .is_some_and(|id| !canonical_uuid(id))
        {
            return Err(Error::Invalid);
        }
        let target = State::Completed {
            job_id: id.into(),
            catalog_sha256: catalog_sha256.into(),
            publication_id,
        };
        self.change(key, |state| match state {
            State::Submitted { job_id } if job_id == id => Ok(target.clone()),
            _ if state == &target => Ok(state.clone()),
            _ => Err(Error::Invalid),
        })
    }
    pub(crate) fn fail(&mut self, key: &str, code: FailureCode) -> Result<(), Error> {
        self.change(key, |state| match state {
            State::Pending | State::Sending { .. } => Ok(State::Failed {
                job_id: None,
                code: code.name().into(),
            }),
            State::Submitted { job_id } => Ok(State::Failed {
                job_id: Some(job_id.clone()),
                code: code.name().into(),
            }),
            _ => Err(Error::Invalid),
        })
    }
    fn change(
        &mut self,
        key: &str,
        change: impl FnOnce(&State) -> Result<State, Error>,
    ) -> Result<(), Error> {
        let mut ledger = self.ledger.clone();
        let entry = ledger.entries.get_mut(key).ok_or(Error::Invalid)?;
        entry.state = change(&entry.state)?;
        self.commit(ledger)
    }
    fn commit(&mut self, ledger: Ledger) -> Result<(), Error> {
        ledger.write(&self.directory)?;
        self.ledger = ledger;
        Ok(())
    }
}
