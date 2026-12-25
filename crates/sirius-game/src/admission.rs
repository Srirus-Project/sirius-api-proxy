//! How many calls run at the same time, and which of them a reload waits for.
use crate::{
    metrics::{waiting, Lock},
    settings::UpstreamConfig,
};
use sirius_core::{error::AppError, region::Region};
use tokio::{
    sync::{RwLock, RwLockReadGuard, RwLockWriteGuard, Semaphore, SemaphorePermit},
    time::{timeout_at, Instant},
};

pub(crate) struct Admission {
    region: Region,
    /// `upstream.max_inflight`
    calls: Semaphore,
    /// Anonymous call slots while `session_lock` is true (accounts use their own lock).
    anonymous: Semaphore,
    /// Shared by the calls that run, so that a reload can have it for itself.
    running: RwLock<()>,
}
/// A call that may run, until it is dropped.
pub(crate) struct Admitted<'a> {
    _running: RwLockReadGuard<'a, ()>,
    _call: SemaphorePermit<'a>,
}
impl Admission {
    pub(crate) fn new(region: Region, upstream: &UpstreamConfig) -> Self {
        Self {
            region,
            calls: Semaphore::new(upstream.max_inflight),
            anonymous: Semaphore::new(upstream.anonymous_slots()),
            running: RwLock::new(()),
        }
    }
    pub(crate) async fn admit(&self, deadline: Instant) -> Result<Admitted<'_>, AppError> {
        let call = waiting(self.region, Lock::Admission, self.calls.acquire());
        let call = timeout_at(deadline, call).await;
        let call = call.map_err(|_| AppError::Timeout)?;
        let call = call.map_err(|_| AppError::Transport)?;
        let running = timeout_at(deadline, self.running.read()).await;
        Ok(Admitted {
            _running: running.map_err(|_| AppError::Timeout)?,
            _call: call,
        })
    }
    /// One of `upstream.anonymous_max_inflight` slots.
    pub(crate) async fn anonymous_slot(&self) -> Result<SemaphorePermit<'_>, AppError> {
        let slot = waiting(self.region, Lock::AnonymousSlot, self.anonymous.acquire()).await;
        slot.map_err(|_| AppError::Transport)
    }
    /// Waits for the calls that run and keeps new ones out.
    pub(crate) async fn drained(&self) -> RwLockWriteGuard<'_, ()> {
        self.running.write().await
    }
    /// Every place for a call, so that the next one waits.
    #[cfg(test)]
    pub(crate) async fn fill_for_test(&self) -> SemaphorePermit<'_> {
        let all = self.calls.available_permits() as u32;
        self.calls.acquire_many(all).await.unwrap()
    }
    /// Every slot for an anonymous call.
    #[cfg(test)]
    pub(crate) async fn fill_anonymous_for_test(&self) -> SemaphorePermit<'_> {
        let all = self.anonymous.available_permits() as u32;
        self.anonymous.acquire_many(all).await.unwrap()
    }
}
