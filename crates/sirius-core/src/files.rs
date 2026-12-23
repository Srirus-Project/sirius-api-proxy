//! Files with secrets, and writes that must reach the disk.
use crate::error::AppError;
use std::{
    fs::{File, OpenOptions},
    io::Read,
    path::Path,
};

/// Options that create a file only its owner can access (mode 0600 on Unix).
pub fn private_options() -> OpenOptions {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}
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
pub fn sync_existing_file(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let file = OpenOptions::new().write(true).open(path)?;
    #[cfg(not(windows))]
    let file = File::open(path)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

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
        private_options()
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap()
            .write_all(b"12345")
            .unwrap();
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
}
