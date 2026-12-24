//! The directory `completed`: one file for every completed delivery that left the ledger. It keeps
//! their identities for good, so that nothing is delivered twice.
use super::{identity::valid_key, ledger::Entry, Error, State};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// The archive of a state directory.
pub(super) struct Archive<'a>(pub(super) &'a Path);
impl Archive<'_> {
    fn directory(&self) -> PathBuf {
        self.0.join("completed")
    }
    fn path(&self, key: &str) -> PathBuf {
        self.directory().join(format!("{key}.json"))
    }
    pub(super) fn read(&self, key: &str) -> Result<Option<Entry>, Error> {
        if !valid_key(key) {
            return Err(Error::Invalid);
        }
        match fs::symlink_metadata(self.directory()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            _ => return Err(Error::Storage),
        }
        let path = self.path(key);
        let metadata = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_file() && !m.file_type().is_symlink() && m.len() <= 65536 => m,
            _ => return Err(Error::Storage),
        };
        let mut bytes = Vec::new();
        File::open(&path)
            .map_err(|_| Error::Storage)?
            .take(65537)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::Storage)?;
        if bytes.len() as u64 != metadata.len() {
            return Err(Error::Storage);
        }
        let entry: Entry = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
        if entry.identity.key().map_err(|_| Error::Storage)? != key
            || !entry.state.valid()
            || !matches!(entry.state, State::Completed { .. })
        {
            return Err(Error::Storage);
        }
        Ok(Some(entry))
    }
    /// Adds the file of `key`, which must not exist.
    pub(super) fn write(&self, key: &str, entry: &Entry) -> Result<(), Error> {
        let directory = self.directory();
        fs::create_dir_all(&directory).map_err(|_| Error::Storage)?;
        let metadata = fs::symlink_metadata(&directory).map_err(|_| Error::Storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(Error::Storage);
        }
        let bytes = serde_json::to_vec(entry).map_err(|_| Error::Storage)?;
        let mut file = tempfile::NamedTempFile::new_in(&directory).map_err(|_| Error::Storage)?;
        file.write_all(&bytes).map_err(|_| Error::Storage)?;
        file.as_file().sync_all().map_err(|_| Error::Storage)?;
        file.persist_noclobber(self.path(key))
            .map_err(|_| Error::Storage)?;
        Ok(())
    }
    /// Makes the file of `key` durable, with the directories that lead to it.
    pub(super) fn sync(&self, key: &str) -> Result<(), Error> {
        sirius_core::files::sync_existing_file(&self.path(key)).map_err(|_| Error::Storage)?;
        #[cfg(unix)]
        for directory in [self.directory().as_path(), self.0] {
            File::open(directory)
                .and_then(|directory| directory.sync_all())
                .map_err(|_| Error::Storage)?;
        }
        Ok(())
    }
}
