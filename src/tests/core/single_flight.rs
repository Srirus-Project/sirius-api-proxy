//! Coalescing of identical concurrent work.

use crate::error::AppError;
use std::{sync::Arc, time::Duration};

#[tokio::test]
async fn single_flight_shares_one_execution_and_its_errors() {
    use crate::single_flight::SingleFlight;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
        assert_eq!(flight.len(), 1);
        gate.add_permits(1);
        for task in tasks {
            match (task.await.unwrap(), &outcome) {
                (Ok(value), Ok(expected)) => assert_eq!(value, *expected),
                (Err(AppError::Grpc(14)), Err(_)) => {}
                (other, _) => panic!("unexpected outcome {other:?}"),
            }
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(flight.len(), 0);
    }
}

#[tokio::test]
async fn single_flight_hands_over_on_cancellation_and_bounds_joined_waits() {
    use crate::single_flight::SingleFlight;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
    assert_eq!(flight.len(), 0);
    assert_eq!(spawn(None, 3).await.unwrap().unwrap(), 3);
    follower_gate.add_permits(1);
    assert_eq!(follower.await.unwrap().unwrap(), 2);
    assert_eq!(runs.load(Ordering::SeqCst), 3);
    assert_eq!(flight.len(), 0);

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
    assert_eq!(flight.len(), 0);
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
