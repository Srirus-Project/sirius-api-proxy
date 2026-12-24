//! The managed state directory: `owner.lock`, the ownership marker `sirius-git.json` and the bare
//! repository `repository.git`. A directory that already holds something else is refused.
use crate::error::Error;
use serde_json::{json, Value};
use sirius_core::{
    file_lock::Exclusive,
    region::{is_deprecated_alias, Region},
    scope::Scope,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const LOCK: &str = "owner.lock";
const MARKER: &str = "sirius-git.json";
const REPOSITORY: &str = "repository.git";
const MAX_MARKER: u64 = 4096;

/// An owned, locked state directory; the lock is held until this value is dropped.
pub(crate) struct StateDirectory {
    _owner: Exclusive,
    path: PathBuf,
}
impl StateDirectory {
    /// Creates or opens the state of `scope` in `destination`: ownership, lock and marker checks
    /// shared by publication and adoption.
    pub(crate) fn own(destination: &Path, scope: &Scope) -> Result<Self, Error> {
        if let Ok(meta) = fs::symlink_metadata(destination) {
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(Error::Ownership);
            }
        }
        fs::create_dir_all(destination).map_err(|_| Error::Snapshot)?;
        let path =
            without_verbatim_prefix(fs::canonicalize(destination).map_err(|_| Error::Snapshot)?);
        let state = Self {
            _owner: lock(&path)?,
            path,
        };
        state.check_marker(scope)?;
        if fs::symlink_metadata(state.repository())
            .is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink())
        {
            return Err(Error::Ownership);
        }
        Ok(state)
    }
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
    pub(crate) fn repository(&self) -> PathBuf {
        self.path.join(REPOSITORY)
    }
    fn check_marker(&self, scope: &Scope) -> Result<(), Error> {
        let marker = self.path.join(MARKER);
        let expected = json!({"schema_version":1,"scope":scope});
        if marker.exists() {
            let meta = fs::symlink_metadata(&marker).map_err(|_| Error::Ownership)?;
            if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > MAX_MARKER {
                return Err(Error::Ownership);
            }
            let mut existing: Value =
                serde_json::from_slice(&fs::read(&marker).map_err(|_| Error::Ownership)?)
                    .map_err(|_| Error::Ownership)?;
            let legacy = existing
                .get_mut("scope")
                .is_some_and(replace_deprecated_region);
            if existing != expected {
                return Err(Error::Ownership);
            }
            if legacy {
                self.write_marker(&marker, &expected)?;
            }
        } else {
            let only_the_lock = fs::read_dir(&self.path)
                .map_err(|_| Error::Ownership)?
                .all(|entry| entry.is_ok_and(|entry| entry.file_name() == LOCK));
            if !only_the_lock {
                return Err(Error::Ownership);
            }
            self.write_marker(&marker, &expected)?;
        }
        Ok(())
    }
    fn write_marker(&self, marker: &Path, expected: &Value) -> Result<(), Error> {
        let mut file = tempfile::NamedTempFile::new_in(&self.path).map_err(|_| Error::Snapshot)?;
        file.write_all(&serde_json::to_vec(expected).map_err(|_| Error::Snapshot)?)
            .map_err(|_| Error::Snapshot)?;
        file.as_file().sync_all().map_err(|_| Error::Snapshot)?;
        file.persist(marker).map_err(|_| Error::Snapshot)?;
        Ok(())
    }
}
fn lock(directory: &Path) -> Result<Exclusive, Error> {
    let lock = directory.join(LOCK);
    if fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file() || m.file_type().is_symlink()) {
        return Err(Error::Ownership);
    }
    let owner = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)
        .map_err(|_| Error::Snapshot)?;
    Exclusive::acquire(owner).map_err(|_| Error::Locked)
}
/// Markers and publications written before 1.2.1 may record the deprecated alias of `hk`. Reads it
/// as `hk` in a recorded scope, so that the alias is never kept or written, and answers whether it
/// was there.
pub(crate) fn replace_deprecated_region(scope: &mut Value) -> bool {
    let Some(recorded) = scope.pointer_mut("/region") else {
        return false;
    };
    let region = recorded
        .as_str()
        .filter(|name| is_deprecated_alias(name))
        .and_then(Region::from_recorded_name);
    if let Some(region) = region {
        *recorded = json!(region);
    }
    region.is_some()
}
/// Windows canonical paths use the `\\?\` verbatim form, which Git for Windows rejects
/// (`cannot mkdir ...: Invalid argument`). Convert drive and UNC forms back to ordinary
/// absolute paths; other platforms and other verbatim forms are returned unchanged.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_windows_paths_become_plain_absolute_paths() {
        for (input, expected) in [
            (r"\\?\C:\Temp\git-state", r"C:\Temp\git-state"),
            (r"\\?\UNC\server\share\git", r"\\server\share\git"),
            (r"\\?\Volume{0}\git", r"\\?\Volume{0}\git"),
            ("/var/lib/sirius/git", "/var/lib/sirius/git"),
        ] {
            assert_eq!(
                without_verbatim_prefix(PathBuf::from(input)),
                PathBuf::from(expected)
            );
        }
    }
}
