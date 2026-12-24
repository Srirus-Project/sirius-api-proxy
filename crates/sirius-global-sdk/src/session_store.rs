//! Global SDK sessions shared by every region of a deployment. One SDK identity (uid) is one
//! Bilibili account. The official client revalidates it with `cache.login` once per launch and
//! then logs in to one server. So the regions of a deployment share the revalidated identity
//! instead of each sending its own `cache.login`, and an SDK refusal (for example a
//! risk-control block or a CAPTCHA) stops every region at once.
//!
//! With `global_login.state_directory`, the session and the refusal survive restarts. A restart
//! within the `id_token` lifetime sends no SDK request, and a refused identity is not retried
//! before `sdk_refusal_retry_seconds`. Processes sharing the directory (the service and
//! `global-account verify`) serialize `cache.login` with a lock file and read each other's
//! results.
use crate::{
    identity::SdkAccount,
    session::SdkSession,
    session_file::{fingerprint, SessionFile},
};
use sirius_core::error::AppError;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

/// Deployment-wide registry: one [`SdkSession`] per SDK identity (uid and access key).
pub struct SdkSessions {
    directory: Option<PathBuf>,
    entries: Mutex<HashMap<(String, String), Weak<SdkSession>>>,
}
impl SdkSessions {
    /// Memory-only sessions, or sessions persisted in `directory` (created 0700 if missing).
    pub fn open(directory: Option<&Path>) -> Result<Arc<Self>, AppError> {
        if let Some(directory) = directory {
            let unavailable = || AppError::Config("global_login.state_directory is unavailable");
            if !directory.exists() {
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(directory).map_err(|_| unavailable())?;
            }
            if !std::fs::metadata(directory)
                .map_err(|_| unavailable())?
                .is_dir()
            {
                return Err(unavailable());
            }
        }
        Ok(Arc::new(Self {
            directory: directory.map(Path::to_path_buf),
            entries: Mutex::new(HashMap::new()),
        }))
    }
    /// The shared session of `sdk`'s identity. A different access key for the same uid (a
    /// replaced identity file) is another session with its own state file.
    pub fn session(&self, sdk: &SdkAccount) -> Arc<SdkSession> {
        let key = (sdk.uid.clone(), fingerprint(&sdk.access_key));
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, entry| entry.strong_count() > 0);
        if let Some(existing) = entries.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let directory = self.directory.as_deref();
        let file = directory.map(|directory| SessionFile::new(directory, sdk));
        let session = Arc::new(SdkSession::new(file));
        entries.insert(key, Arc::downgrade(&session));
        session
    }
}
