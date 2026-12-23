//! In-process shared execution of identical in-flight reads. Not a cache: an entry lives only
//! while its call runs and is removed before the outcome is published.
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex},
};
use tokio::sync::OnceCell;

type Cell<V> = Arc<OnceCell<V>>;

pub struct SingleFlight<V> {
    inflight: Mutex<HashMap<[u8; 32], Cell<V>>>,
}
/// The leader's map entry. Released when the call finishes, is cancelled or panics; only the
/// entry this registration inserted is removed.
struct Registration<'a, V> {
    flight: &'a SingleFlight<V>,
    key: [u8; 32],
    cell: Cell<V>,
    released: bool,
}
impl<V> Registration<'_, V> {
    fn release(&mut self) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        let mut inflight = self
            .flight
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if inflight
            .get(&self.key)
            .is_some_and(|cell| Arc::ptr_eq(cell, &self.cell))
        {
            inflight.remove(&self.key);
        }
    }
}
impl<V> Drop for Registration<'_, V> {
    fn drop(&mut self) {
        self.release();
    }
}
impl<V> Default for SingleFlight<V> {
    fn default() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }
}
impl<V: Clone + Send + Sync> SingleFlight<V> {
    pub fn new() -> Self {
        Self::default()
    }
    /// Concurrent callers with `key` share one execution and clone its outcome, errors included.
    /// A caller that joins waits only until its own `deadline` and then gets `timed_out`. If the
    /// running caller is cancelled, one waiting caller runs its own `fetch` instead; callers
    /// arriving after that start a new execution.
    pub async fn run<F, Fut>(
        &self,
        key: [u8; 32],
        deadline: tokio::time::Instant,
        timed_out: V,
        fetch: F,
    ) -> V
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = V>,
    {
        let (cell, registration) = {
            let mut inflight = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
            match inflight.get(&key) {
                Some(cell) => (cell.clone(), None),
                None => {
                    let cell = Cell::default();
                    inflight.insert(key, cell.clone());
                    let registration = Registration {
                        flight: self,
                        key,
                        cell: cell.clone(),
                        released: false,
                    };
                    (cell, Some(registration))
                }
            }
        };
        match registration {
            // No outer timeout: `fetch` enforces the same deadline itself.
            Some(mut registration) => cell
                .get_or_init(|| async move {
                    let value = fetch().await;
                    // Leave the map before publishing, so no later caller receives an outcome
                    // that was already complete when it arrived.
                    registration.release();
                    value
                })
                .await
                .clone(),
            None => tokio::time::timeout_at(deadline, cell.get_or_init(fetch))
                .await
                .map_or(timed_out, V::clone),
        }
    }
    /// Executions in progress.
    #[cfg(test)]
    fn running(&self) -> usize {
        self.inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::SingleFlight;
    use crate::error::AppError;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::Duration,
    };

    #[tokio::test]
    async fn single_flight_shares_one_execution_and_its_errors() {
        for outcome in [Ok(7), Err(AppError::Grpc(14))] {
            let flight = Arc::new(SingleFlight::<Result<u32, AppError>>::new());
            let runs = Arc::new(AtomicUsize::new(0));
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            let tasks = (0..20)
                .map(|_| {
                    let (flight, runs, gate) = (flight.clone(), runs.clone(), gate.clone());
                    let outcome = outcome.clone();
                    tokio::spawn(async move {
                        flight
                            .run([1; 32], deadline, Err(AppError::Timeout), || async move {
                                runs.fetch_add(1, Ordering::SeqCst);
                                gate.acquire().await.unwrap().forget();
                                outcome
                            })
                            .await
                    })
                })
                .collect::<Vec<_>>();
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(flight.running(), 1);
            gate.add_permits(1);
            for task in tasks {
                match (task.await.unwrap(), &outcome) {
                    (Ok(value), Ok(expected)) => assert_eq!(value, *expected),
                    (Err(AppError::Grpc(14)), Err(_)) => {}
                    (other, _) => panic!("unexpected outcome {other:?}"),
                }
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);
            assert_eq!(flight.running(), 0);
        }
    }

    #[tokio::test]
    async fn single_flight_hands_over_on_cancellation_and_bounds_joined_waits() {
        let flight = Arc::new(SingleFlight::<Result<u32, AppError>>::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        let spawn = |gate: Option<Arc<tokio::sync::Semaphore>>, value: u32| {
            let (flight, runs) = (flight.clone(), runs.clone());
            tokio::spawn(async move {
                flight
                    .run([2; 32], deadline, Err(AppError::Timeout), || async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        if let Some(gate) = gate {
                            gate.acquire().await.unwrap().forget();
                        }
                        Ok(value)
                    })
                    .await
            })
        };
        let wait_runs = |count: usize| {
            let runs = runs.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while runs.load(Ordering::SeqCst) < count {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap()
            }
        };
        let never = Arc::new(tokio::sync::Semaphore::new(0));
        let leader = spawn(Some(never.clone()), 1);
        wait_runs(1).await;
        let follower_gate = Arc::new(tokio::sync::Semaphore::new(0));
        let follower = spawn(Some(follower_gate.clone()), 2);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        leader.abort();
        assert!(leader.await.unwrap_err().is_cancelled());
        // One joined caller runs its own call; it is not registered, so a newcomer starts afresh.
        wait_runs(2).await;
        assert_eq!(flight.running(), 0);
        assert_eq!(spawn(None, 3).await.unwrap().unwrap(), 3);
        follower_gate.add_permits(1);
        assert_eq!(follower.await.unwrap().unwrap(), 2);
        assert_eq!(runs.load(Ordering::SeqCst), 3);
        assert_eq!(flight.running(), 0);

        // A joined caller stops at its own deadline; the running call still completes.
        let flight = SingleFlight::<Result<u32, AppError>>::new();
        let leader = flight.run(
            [3; 32],
            tokio::time::Instant::now() + Duration::from_secs(5),
            Err(AppError::Timeout),
            || async {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(1)
            },
        );
        let started = tokio::time::Instant::now();
        let follower = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            flight
                .run(
                    [3; 32],
                    started + Duration::from_millis(60),
                    Err(AppError::Timeout),
                    || async { Ok(2) },
                )
                .await
        };
        let (leader, follower) = tokio::join!(leader, follower);
        assert_eq!(leader.unwrap(), 1);
        assert!(matches!(follower, Err(AppError::Timeout)));
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert_eq!(flight.running(), 0);
        // A completed outcome is never handed to a later caller.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let fetch = |value| move || async move { Ok(value) };
        assert_eq!(
            flight
                .run([3; 32], deadline, Err(AppError::Timeout), fetch(4))
                .await
                .unwrap(),
            4
        );
        assert_eq!(
            flight
                .run([3; 32], deadline, Err(AppError::Timeout), fetch(5))
                .await
                .unwrap(),
            5
        );
    }
}
