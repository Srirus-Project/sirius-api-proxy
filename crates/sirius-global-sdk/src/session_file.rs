//! The state file of one SDK identity and the lock file beside it.
//!
//! State files are private (0600 on Unix) and never logged. They hold the uid, `id_token`, `mid`
//! and a fingerprint of the access key, never the key itself. A file that cannot be used is a
//! warning: the session then lives in memory only.
use crate::{
    id_token,
    identity::{header_safe, SdkAccount},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sirius_core::{
    digest::digest,
    error::AppError,
    file_lock::Exclusive,
    files::{private_options, read_private_file},
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const SCHEMA: u32 = 1;
const MAX_FILE_BYTES: u64 = 16 * 1024;
const LOCK_POLL: Duration = Duration::from_millis(50);

/// An SDK refusal of the identity: the SDK's numeric code and when it was received.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub code: i64,
    pub at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Persisted {
    schema: u32,
    uid: String,
    access_key_fingerprint: String,
    #[serde(default)]
    id_token: String,
    #[serde(default)]
    mid: Option<String>,
    #[serde(default)]
    validated_at: Option<DateTime<Utc>>,
    #[serde(default)]
    refusal: Option<Refusal>,
}

/// What a state file says about its identity.
pub(crate) struct Loaded {
    pub account: Option<SdkAccount>,
    pub validated_at: Option<DateTime<Utc>>,
    pub refusal: Option<Refusal>,
}

/// The first eight bytes of the SHA-256.
fn hex16(value: &str) -> String {
    let mut hash = digest(value.as_bytes());
    hash.truncate(16);
    hash
}
/// Tells one access key of a uid from another without showing it.
pub(crate) fn fingerprint(access_key: &str) -> String {
    hex16(access_key)
}

pub(crate) struct SessionFile {
    path: PathBuf,
    uid: String,
    access_key: String,
    access_key_fingerprint: String,
}
impl SessionFile {
    pub fn new(directory: &Path, sdk: &SdkAccount) -> Self {
        let fingerprint = fingerprint(&sdk.access_key);
        let name = hex16(&format!("{}\n{fingerprint}", sdk.uid));
        Self {
            path: directory.join(format!("sdk-session-{name}.json")),
            uid: sdk.uid.clone(),
            access_key: sdk.access_key.clone(),
            access_key_fingerprint: fingerprint,
        }
    }
    fn beside(&self, suffix: &str) -> PathBuf {
        let mut name = self.path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    }
    /// Exclusion between the processes that share the directory, waiting until `deadline`.
    /// `None`: the lock file cannot be used and the caller goes on without it.
    pub async fn lock(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<Exclusive>, AppError> {
        let Ok(handle) = private_options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.beside(".lock"))
        else {
            tracing::warn!(
                error_code = "sdk_session_lock_unavailable",
                "Global SDK session lock file is unavailable; continuing without it"
            );
            return Ok(None);
        };
        loop {
            let attempt = handle
                .try_clone()
                .map_err(std::fs::TryLockError::Error)
                .and_then(Exclusive::acquire);
            match attempt {
                Ok(held) => return Ok(Some(held)),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if tokio::time::Instant::now() + LOCK_POLL >= deadline {
                        return Err(AppError::Timeout);
                    }
                    tokio::time::sleep(LOCK_POLL).await;
                }
                Err(std::fs::TryLockError::Error(_)) => {
                    tracing::warn!(
                        error_code = "sdk_session_lock_unavailable",
                        "Global SDK session lock failed; continuing without it"
                    );
                    return Ok(None);
                }
            }
        }
    }
    /// The file's state for this identity. A missing file is empty; an unreadable, malformed
    /// or foreign file is ignored with a warning. An `id_token` without a future `exp` is not
    /// adopted (a refusal in the same file still is).
    pub fn read(&self) -> Option<Loaded> {
        let bytes = match read_private_file(
            &self.path,
            MAX_FILE_BYTES,
            "unavailable",
            "invalid",
            "not private",
        ) {
            Ok(bytes) => bytes,
            Err(_) if !self.path.exists() => return None,
            Err(_) => {
                tracing::warn!(
                    error_code = "sdk_session_state_ignored",
                    "Global SDK session state is unreadable, too large or not private; ignored"
                );
                return None;
            }
        };
        let Some(p) = serde_json::from_slice::<Persisted>(&bytes)
            .ok()
            .filter(|p| {
                p.schema == SCHEMA
                    && p.uid == self.uid
                    && p.access_key_fingerprint == self.access_key_fingerprint
            })
        else {
            tracing::warn!(
                error_code = "sdk_session_state_ignored",
                "Global SDK session state is malformed or belongs to another identity; ignored"
            );
            return None;
        };
        let account = (p.refusal.is_none()
            && header_safe(&p.id_token)
            && id_token::expiry(&p.id_token).is_some()
            && !id_token::expiring(&p.id_token, Utc::now())
            && p.mid.as_deref().is_none_or(header_safe))
        .then(|| SdkAccount {
            uid: self.uid.clone(),
            access_key: self.access_key.clone(),
            id_token: p.id_token,
            mid: p.mid,
        });
        Some(Loaded {
            account,
            validated_at: p.validated_at,
            refusal: p.refusal,
        })
    }
    /// Replaces the file. `account` is the identity whose `id_token` may be used again.
    pub fn write(
        &self,
        account: Option<&SdkAccount>,
        validated_at: Option<DateTime<Utc>>,
        refusal: Option<Refusal>,
    ) {
        let persisted = Persisted {
            schema: SCHEMA,
            uid: self.uid.clone(),
            access_key_fingerprint: self.access_key_fingerprint.clone(),
            id_token: account.map(|a| a.id_token.clone()).unwrap_or_default(),
            mid: account.and_then(|a| a.mid.clone()),
            validated_at,
            refusal,
        };
        if self.replace(&persisted).is_err() {
            tracing::warn!(
                error_code = "sdk_session_persist_failed",
                "Global SDK session state could not be written; it stays in memory"
            );
        }
    }
    fn replace(&self, persisted: &Persisted) -> std::io::Result<()> {
        use std::io::Write;
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let bytes = serde_json::to_vec(persisted).map_err(std::io::Error::other)?;
        let temporary = self.beside(&format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let result = private_options()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .and_then(|mut f| f.write_all(&bytes).and_then(|_| f.sync_all()))
            .and_then(|_| std::fs::rename(&temporary, &self.path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
}
