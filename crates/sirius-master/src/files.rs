//! Bounded reads and writes that reach the disk.
use crate::error::MasterError;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

pub(crate) fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, MasterError> {
    let file = fs::File::open(path)?;
    if file.metadata()?.len() > limit {
        return Err(MasterError::Limit);
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(MasterError::Limit);
    }
    Ok(bytes)
}
/// Like [`read_bounded`], but never through a symbolic link.
pub(crate) fn read_regular(path: &Path, limit: u64) -> Result<Vec<u8>, MasterError> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(MasterError::Format);
    }
    read_bounded(path, limit)
}
/// Write a file of a directory that is not published yet.
pub(crate) fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), MasterError> {
    let mut file = fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
// Unix supports fsync on directory handles. Windows File::open cannot open a
// directory as a normal file. Every data file and CURRENT is still synced
// through its writable handle before atomic publication on all platforms.
pub(crate) fn sync_directory(path: &Path) -> Result<(), MasterError> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
/// Exchange a small file beside the snapshots, so that a reader sees the old or the new one.
pub(crate) fn replace(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), MasterError> {
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(directory.join(name))
        .map_err(|err| MasterError::Io(err.error))?;
    sync_directory(directory)
}
