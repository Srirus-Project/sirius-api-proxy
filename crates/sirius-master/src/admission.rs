//! Bounds decoded Master table bytes held for reads and responses.
//!
//! Every table read loads, hashes and checks a whole file (up to `limits::MAX_JSON`) and keeps the
//! bytes until the connection has taken the last of them. A process-wide gate admits at most
//! `TABLE_READS` of them: about 24 MB with real tables of about 1.5 MB, 16 x 64 MiB in theory.
//! Waiters queue in FIFO order for `TABLE_WAIT`, then answer 503 `master_unavailable`. The body of
//! a 200 keeps the permit (`sirius-master-http`), so slow clients hold permits. Manifests, history
//! and bundles (which have their own gate) are not admitted here. Nothing is configurable.
use sirius_core::error::AppError;
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const TABLE_READS: usize = 16;
const TABLE_WAIT: Duration = Duration::from_secs(5);
const WARN_EVERY_SECS: u64 = 60;
static TABLES: LazyLock<Gate> = LazyLock::new(|| Gate {
    permits: Arc::new(Semaphore::new(TABLE_READS)),
    wait: TABLE_WAIT,
});

#[derive(Clone)]
pub struct Gate {
    permits: Arc<Semaphore>,
    wait: Duration,
}
impl Gate {
    /// The process-wide table gate; every region of one process shares its budget.
    pub fn tables() -> Gate {
        TABLES.clone()
    }
    /// A gate of its own, so that a test can fill it.
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(permits: usize, wait: Duration) -> Gate {
        Gate {
            permits: Arc::new(Semaphore::new(permits)),
            wait,
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn available(&self) -> usize {
        self.permits.available_permits()
    }
    /// Waits up to the gate's budget; the database read deadline, if any, starts afterwards.
    pub async fn admit(&self) -> Result<Admission, AppError> {
        match tokio::time::timeout(self.wait, self.permits.clone().acquire_owned()).await {
            Ok(Ok(permit)) => Ok(Admission {
                _permit: Arc::new(permit),
            }),
            _ => {
                warn_busy();
                Err(AppError::MasterUnavailable)
            }
        }
    }
}
/// A busy 503 shares its code with integrity failures; this line tells them apart.
fn warn_busy() {
    static ORIGIN: LazyLock<Instant> = LazyLock::new(Instant::now);
    static LAST: AtomicU64 = AtomicU64::new(0);
    // Offset by the interval so the first rejection always logs.
    let now = ORIGIN.elapsed().as_secs() + WARN_EVERY_SECS;
    let last = LAST.load(Ordering::Relaxed);
    if now >= last + WARN_EVERY_SECS
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!(
            error_code = "master_read_busy",
            "Master table read admission wait exceeded; answering 503"
        );
    }
}

/// One admitted table read. Clones share the permit, so a clone moved into a blocking read
/// keeps it until that read finishes even if the request is cancelled.
#[derive(Clone)]
pub struct Admission {
    _permit: Arc<OwnedSemaphorePermit>,
}
