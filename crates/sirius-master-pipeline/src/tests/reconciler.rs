//! When a stage works. The clock is the one of the test, so every time is exact.

use crate::reconciler::{doubled, reconcile, PublicationStage};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    sync::{watch, Notify},
    task::JoinHandle,
    time::{sleep, Instant},
};

const INTERVAL: Duration = Duration::from_secs(60);

/// What a [`Probe`] has done, in seconds since its creation.
#[derive(Clone)]
struct Record {
    created: Instant,
    started: Arc<Mutex<Vec<u64>>>,
    completed: Arc<Mutex<Vec<u64>>>,
    stopped: Arc<AtomicUsize>,
}
impl Record {
    fn new() -> Self {
        Self {
            created: Instant::now(),
            started: Default::default(),
            completed: Default::default(),
            stopped: Default::default(),
        }
    }
    fn note(&self, list: &Mutex<Vec<u64>>) {
        list.lock().unwrap().push(self.created.elapsed().as_secs());
    }
    fn started(&self) -> Vec<u64> {
        self.started.lock().unwrap().clone()
    }
    fn completed(&self) -> Vec<u64> {
        self.completed.lock().unwrap().clone()
    }
    fn stopped(&self) -> usize {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// A stage whose passes take a while and do nothing.
struct Probe {
    takes: Duration,
    wake: Arc<Notify>,
    record: Record,
}
impl PublicationStage for Probe {
    async fn pass(&mut self) {
        self.record.note(&self.record.started);
        sleep(self.takes).await;
        self.record.note(&self.record.completed);
    }
    fn pause(&self) -> Duration {
        INTERVAL
    }
    async fn woken(&mut self) {
        self.wake.notified().await;
    }
    fn stopped(&mut self) {
        self.record.stopped.fetch_add(1, Ordering::SeqCst);
    }
}
/// Starts a probe whose passes take this long, with the interval of one minute.
fn start(
    takes: Duration,
    wake: &Arc<Notify>,
    stop: &watch::Receiver<bool>,
) -> (JoinHandle<()>, Record) {
    let record = Record::new();
    let probe = Probe {
        takes,
        wake: wake.clone(),
        record: record.clone(),
    };
    let task = tokio::spawn(reconcile(probe, stop.clone()));
    (task, record)
}

#[tokio::test(start_paused = true)]
async fn a_stage_works_at_the_start_and_an_interval_after_every_pass() {
    let (stop, stopping) = watch::channel(false);
    let (task, record) = start(Duration::from_secs(5), &Arc::default(), &stopping);
    sleep(Duration::from_secs(150)).await;
    assert_eq!(record.started(), [0, 65, 130]);
    assert_eq!(record.completed(), [5, 70, 135]);
    assert_eq!(record.stopped(), 0);
    // The stop ends the wait as well as a pass, and it is told once.
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(record.created.elapsed().as_secs(), 150);
    assert_eq!(record.stopped(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_wake_up_starts_the_next_pass_and_counts_once_during_a_pass() {
    let wake = Arc::new(Notify::new());
    let (stop, stopping) = watch::channel(false);
    let (task, record) = start(Duration::from_secs(5), &wake, &stopping);
    // While the first pass runs: it may have read the source before, so one more has to follow.
    sleep(Duration::from_secs(2)).await;
    for _ in 0..3 {
        wake.notify_one();
    }
    sleep(Duration::from_secs(18)).await;
    assert_eq!(record.started(), [0, 5]);
    // While the stage waits.
    wake.notify_one();
    sleep(Duration::from_secs(70)).await;
    assert_eq!(record.started(), [0, 5, 20, 85]);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_a_pass_that_hangs() {
    let (stop, stopping) = watch::channel(false);
    let (task, record) = start(Duration::MAX, &Arc::default(), &stopping);
    sleep(Duration::from_secs(1000)).await;
    assert_eq!(record.started(), [0]);
    stop.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(record.created.elapsed().as_secs(), 1000);
    assert!(record.completed().is_empty());
    assert_eq!(record.stopped(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stage_that_is_stopped_before_its_start_never_works() {
    let (task, record) = start(INTERVAL, &Arc::default(), &watch::channel(true).1);
    task.await.unwrap();
    assert!(record.started().is_empty());
    assert_eq!(record.stopped(), 1);
    // Nobody is left who could stop this one, so it ends as well.
    let (stop, stopping) = watch::channel(false);
    let (task, record) = start(INTERVAL, &Arc::default(), &stopping);
    drop(stop);
    task.await.unwrap();
    assert!(record.completed().is_empty());
    assert_eq!(record.stopped(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stage_that_hangs_holds_up_no_other_one() {
    let (stop, stopping) = watch::channel(false);
    let (hanging, stuck) = start(Duration::MAX, &Arc::default(), &stopping);
    let wake = Arc::new(Notify::new());
    let (working, record) = start(Duration::ZERO, &wake, &stopping);
    sleep(Duration::from_secs(10)).await;
    wake.notify_one();
    sleep(Duration::from_secs(70)).await;
    assert_eq!(record.completed(), [0, 10, 70]);
    assert_eq!(stuck.started(), [0]);
    stop.send(true).unwrap();
    hanging.await.unwrap();
    working.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_stage_chooses_its_pause_after_every_pass() {
    struct Failing(Record);
    impl PublicationStage for Failing {
        async fn pass(&mut self) {
            self.0.note(&self.0.started);
        }
        fn pause(&self) -> Duration {
            let failures = self.0.started().len() as u32;
            doubled(Duration::from_secs(10), failures, Duration::from_secs(45))
        }
    }
    let (stop, stopping) = watch::channel(false);
    let record = Record::new();
    let task = tokio::spawn(reconcile(Failing(record.clone()), stopping));
    sleep(Duration::from_secs(170)).await;
    assert_eq!(record.started(), [0, 10, 30, 70, 115, 160]);
    stop.send(true).unwrap();
    task.await.unwrap();
}

#[test]
fn a_wait_doubles_with_every_failure_up_to_its_limit() {
    let minute = Duration::from_secs(60);
    let waits = |failures| doubled(minute, failures, minute * 30).as_secs() / 60;
    assert_eq!(
        [0, 1, 2, 3, 4, 5, 6, 7].map(waits),
        [1, 1, 2, 4, 8, 16, 30, 30]
    );
    // However often it fails.
    assert_eq!([33, 34, 1000, u32::MAX].map(waits), [30; 4]);
    assert_eq!(doubled(minute, 3, minute / 2), minute / 2);
}
