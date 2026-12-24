//! Build a verified pinned archive before sending any successful response bytes.
use crate::{json_shape::validate_json, published::PublishedManifest, tables::File};
use sha2::{Digest, Sha256};
use sirius_core::{digest::digest, error::AppError};
use std::{
    future::Future,
    io::{self, Seek, Write},
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const MAX_ARCHIVE: u64 = 528 * 1024 * 1024;
static GATE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
/// One of the two archives this process may hold at a time, whichever region or service asks.
pub fn permit() -> Result<OwnedSemaphorePermit, AppError> {
    GATE.clone()
        .try_acquire_owned()
        .map_err(|_| AppError::MasterUnavailable)
}
struct Writer {
    file: std::fs::File,
    hash: Sha256,
    len: u64,
}
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > MAX_ARCHIVE.saturating_sub(self.len) {
            return Err(io::Error::other("archive limit"));
        }
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        self.len += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
struct Archive {
    tar: tar::Builder<Writer>,
    permit: OwnedSemaphorePermit,
}
impl Archive {
    fn new(permit: OwnedSemaphorePermit) -> io::Result<Self> {
        Ok(Self {
            tar: tar::Builder::new(Writer {
                file: tempfile::tempfile()?,
                hash: Sha256::new(),
                len: 0,
            }),
            permit,
        })
    }
    fn append(&mut self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        self.tar.append_data(&mut header, name, bytes)
    }
    fn finish(self) -> io::Result<Bundle> {
        let mut writer = self.tar.into_inner()?;
        writer.flush()?;
        writer.file.rewind()?;
        Ok(Bundle {
            file: writer.file,
            etag: format!("\"{:x}\"", writer.hash.finalize()),
            len: writer.len,
            permit: self.permit,
        })
    }
}
/// A finished archive in an anonymous file, at its start. Whoever sends it keeps `permit` until the
/// last read of `file`.
pub struct Bundle {
    pub file: std::fs::File,
    pub etag: String,
    pub len: u64,
    pub permit: OwnedSemaphorePermit,
}
/// The callback must read tables from the selected snapshot, never from CURRENT.
pub async fn build<F, Fut>(
    manifest: PublishedManifest,
    mut load: F,
    permit: OwnedSemaphorePermit,
) -> Result<Bundle, AppError>
where
    F: FnMut(File) -> Fut,
    Fut: Future<Output = Result<Vec<u8>, AppError>>,
{
    tokio::time::timeout(Duration::from_secs(120), async move {
        manifest
            .validate(&manifest.scope)
            .map_err(|_| AppError::MasterUnavailable)?;
        let bytes = serde_json::to_vec(&manifest).map_err(|_| AppError::MasterUnavailable)?;
        if bytes.len() > 4 * 1024 * 1024 {
            return Err(AppError::MasterUnavailable);
        }
        let mut archive = tokio::task::spawn_blocking(move || {
            let mut archive = Archive::new(permit)?;
            archive.append("metadata/manifest.json", &bytes)?;
            Ok::<_, io::Error>(archive)
        })
        .await
        .map_err(|_| AppError::MasterUnavailable)?
        .map_err(|_| AppError::MasterUnavailable)?;
        for file in manifest.files {
            let bytes = load(file.clone()).await?;
            archive = tokio::task::spawn_blocking(move || {
                if bytes.len() as u64 != file.size || digest(&bytes) != file.sha256 {
                    return Err(io::Error::other("invalid table"));
                }
                validate_json(&bytes).map_err(|_| io::Error::other("invalid table"))?;
                archive.append(&format!("tables/{}", file.name), &bytes)?;
                Ok::<_, io::Error>(archive)
            })
            .await
            .map_err(|_| AppError::MasterUnavailable)?
            .map_err(|_| AppError::MasterUnavailable)?;
        }
        tokio::task::spawn_blocking(move || archive.finish())
            .await
            .map_err(|_| AppError::MasterUnavailable)?
            .map_err(|_| AppError::MasterUnavailable)
    })
    .await
    .map_err(|_| AppError::MasterUnavailable)?
}
