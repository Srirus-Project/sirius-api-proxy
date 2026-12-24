//! Files with secrets, and writes that must reach the disk.
use crate::error::AppError;
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

/// Read a private regular file of at most `limit` bytes. On Unix, group/other permission bits
/// must be absent. Errors are fixed phrases and never include contents.
pub fn read_private_file(
    path: &Path,
    limit: u64,
    unavailable: &'static str,
    invalid: &'static str,
    not_private: &'static str,
) -> Result<Vec<u8>, AppError> {
    let file = File::open(path).map_err(|_| AppError::Config(unavailable))?;
    let metadata = file.metadata().map_err(|_| AppError::Config(unavailable))?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(AppError::Config(invalid));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(AppError::Config(not_private));
        }
    }
    #[cfg(not(unix))]
    let _ = not_private;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AppError::Config(unavailable))?;
    if bytes.len() as u64 > limit {
        return Err(AppError::Config(invalid));
    }
    Ok(bytes)
}
/// Flush an existing, already-written file to stable storage. Unix can fsync a read-only
/// descriptor. Windows FlushFileBuffers requires a handle with write access and fails with
/// ERROR_ACCESS_DENIED on a read-only one, so open it writable there (never created or truncated).
pub fn sync_existing_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    #[cfg(not(windows))]
    let file = File::open(path)?;
    file.sync_all()
}
/// Makes the names in a directory durable. Unix supports fsync on directory handles. Windows
/// `File::open` cannot open a directory as a normal file, so nothing happens there.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}
/// Exchanges the file at `path`, or creates it, so that a reader sees the old or the new one and a
/// power failure loses neither. Only its owner may access the new one (mode 0600 on Unix).
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_beside(path, bytes)?.persist(path)?;
    sync_directory(directory_of(path))
}
/// Like [`replace`], but refuses a `path` that exists.
pub fn create(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_beside(path, bytes)?.persist_noclobber(path)?;
    sync_directory(directory_of(path))
}
/// A complete file in the directory of `path`. Dropping it removes it.
fn write_beside(path: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(directory_of(path))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}
fn directory_of(path: &Path) -> &Path {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    parent.unwrap_or(Path::new("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_files_are_bounded_regular_and_closed_to_others() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("secret");
        let read = |path: &Path, limit| {
            read_private_file(path, limit, "unavailable", "invalid", "not private")
        };
        assert!(matches!(
            read(&path, 5),
            Err(AppError::Config("unavailable"))
        ));
        create(&path, b"12345").unwrap();
        sync_existing_file(&path).unwrap();
        assert_eq!(read(&path, 5).unwrap(), b"12345");
        assert!(matches!(read(&path, 4), Err(AppError::Config("invalid"))));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert!(matches!(
                read(directory.path(), u64::MAX - 1),
                Err(AppError::Config("invalid"))
            ));
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
            assert!(matches!(
                read(&path, 5),
                Err(AppError::Config("not private"))
            ));
        }
        assert!(sync_existing_file(&directory.path().join("missing")).is_err());
        assert!(!directory.path().join("missing").exists());
    }

    #[test]
    fn a_file_is_exchanged_as_a_whole_or_not_at_all() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        let names = || {
            let entries = std::fs::read_dir(directory.path()).unwrap();
            let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name()).collect();
            names.sort();
            names
        };
        create(&path, b"first").unwrap();
        let refused = create(&path, b"second").unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        replace(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // What stands in the way stays, and no attempt leaves a file behind.
        let occupied = directory.path().join("occupied");
        std::fs::create_dir_all(occupied.join("file")).unwrap();
        assert!(replace(&occupied, b"third").is_err());
        assert_eq!(names(), ["occupied", "state.json"]);
        assert!(replace(&directory.path().join("missing/file"), b"").is_err());
        assert_eq!(directory_of(Path::new("CURRENT")), Path::new("."));
    }
}
