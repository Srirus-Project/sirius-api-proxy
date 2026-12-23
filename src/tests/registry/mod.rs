//! The standalone Master registry service.

mod consumer;
mod notifications;
mod owner;
mod service;

use serde_json::Value;
use std::time::Duration;

async fn registry_owner_wait(owner: &crate::registry_owner::Worker, status: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = owner.status().await;
            if value["status"] == status {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
