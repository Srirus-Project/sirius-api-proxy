//! Reads that block.

use crate::store::read;
use sirius_core::error::AppError;
use sirius_master::{admission::Gate, error::MasterError};
use std::time::Duration;

#[tokio::test]
async fn a_read_answers_with_its_value_or_the_meaning_of_its_failure() {
    assert_eq!(read(None, || Ok(7)).await.unwrap(), 7);
    let missing = read(None, || Err::<(), _>(MasterError::NotFound)).await;
    assert!(matches!(missing, Err(AppError::NotFound)));
    let damaged = read(None, || Err::<(), _>(MasterError::Integrity)).await;
    assert!(matches!(damaged, Err(AppError::MasterUnavailable)));
    let broken = read(None, || -> Result<(), MasterError> { panic!("synthetic") }).await;
    assert!(matches!(broken, Err(AppError::MasterUnavailable)));
}

#[tokio::test]
async fn a_read_keeps_its_admission_when_the_request_is_gone() {
    let gate = Gate::new(1, Duration::from_millis(50));
    let admission = gate.admit().await.unwrap();
    let (started, running) = tokio::sync::oneshot::channel();
    let (finish, finished) = std::sync::mpsc::channel::<()>();
    let request = tokio::spawn(read(Some(admission), move || {
        started.send(()).unwrap();
        finished.recv().unwrap();
        Ok(())
    }));
    running.await.unwrap();
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(gate.available(), 0);
    finish.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while gate.available() != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
