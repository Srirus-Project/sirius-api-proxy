//! Where the Master workers of one region meet: what each of them reports, and who wakes whom.
use serde_json::{json, Value};
use sirius_core::{error::AppError, scope::Scope};
use sirius_internal::hint::UpdateHint;
use std::sync::{PoisonError, RwLock};
use tokio::sync::Notify;

/// The workers that a region has. Every other one is reported as `disabled`.
#[derive(Clone, Copy, Default)]
pub struct Workers {
    /// Installs what the game announces.
    pub update: bool,
    /// Installs what another service, the owner, publishes.
    pub sync: bool,
    pub git: bool,
    pub database: bool,
}

/// The document that an internal route shows about a worker.
struct Status(RwLock<Value>);
impl Status {
    fn new(present: bool) -> Self {
        let status = if present { "pending" } else { "disabled" };
        Self(RwLock::new(json!({"status": status})))
    }
    fn set(&self, document: Value) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = document;
    }
    fn get(&self) -> Value {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Created once for a region and shared by its workers and its routes.
///
/// A wake-up is remembered until its worker waits for it, also when the worker has not started
/// yet, and any number of them before that count as one: the worker always reads the newest
/// snapshot, so there is nothing to queue.
pub struct PublicationHub {
    scope: Scope,
    has_sync: bool,
    update: Status,
    git: Status,
    database: Status,
    sync_requested: Notify,
    installed_for_git: Notify,
    installed_for_database: Notify,
    installed_for_notices: Notify,
}
impl PublicationHub {
    pub fn new(scope: Scope, workers: Workers) -> Self {
        Self {
            scope,
            has_sync: workers.sync,
            // A region has at most one of the two that install snapshots.
            update: Status::new(workers.update || workers.sync),
            git: Status::new(workers.git),
            database: Status::new(workers.database),
            sync_requested: Notify::new(),
            installed_for_git: Notify::new(),
            installed_for_database: Notify::new(),
            installed_for_notices: Notify::new(),
        }
    }

    /// Reports the updater or the synchronization. A newly installed snapshot wakes everyone who
    /// publishes it; no other report wakes anyone.
    pub fn record_update(&self, document: Value) {
        let installed = document["status"] == "ready" && document["result"]["action"] == "updated";
        self.update.set(document);
        if installed {
            self.installed_for_notices.notify_one();
            self.installed_for_git.notify_one();
            self.installed_for_database.notify_one();
        }
    }
    pub fn update_status(&self) -> Value {
        self.update.get()
    }
    pub(crate) fn record_git(&self, document: Value) {
        self.git.set(document);
    }
    pub fn git_status(&self) -> Value {
        self.git.get()
    }
    pub(crate) fn record_database(&self, document: Value) {
        self.database.set(document);
    }
    pub fn database_status(&self) -> Value {
        self.database.get()
    }

    /// Takes the announcement of an owner. It only wakes the synchronization, which fetches and
    /// verifies the manifest itself.
    pub fn request_sync(&self, hint: &UpdateHint) -> Result<(), AppError> {
        if !self.has_sync {
            return Err(AppError::MasterUnavailable);
        }
        if hint.scope != self.scope
            || hint.content_sha256.len() != 64
            || !hint.content_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(AppError::InvalidRequest);
        }
        self.sync_requested.notify_one();
        Ok(())
    }
    /// Waits until an owner has announced something.
    pub async fn sync_requested(&self) {
        self.sync_requested.notified().await;
    }
    /// Waits until there is a snapshot for the Git publisher.
    pub async fn installed_for_git(&self) {
        self.installed_for_git.notified().await;
    }
    /// Waits until there is a snapshot for the database publisher.
    pub(crate) async fn installed_for_database(&self) {
        self.installed_for_database.notified().await;
    }
    /// Waits until there is a snapshot to announce to consumers.
    pub async fn installed_for_notices(&self) {
        self.installed_for_notices.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::FutureExt;
    use sirius_core::region::{Platform, Region};
    use std::{sync::Arc, time::Duration};

    fn scope() -> Scope {
        Scope {
            region: Region::Jp,
            environment: "release".into(),
            platform: Platform::Ios,
        }
    }
    fn hub() -> PublicationHub {
        PublicationHub::new(
            scope(),
            Workers {
                sync: true,
                git: true,
                database: true,
                ..Default::default()
            },
        )
    }
    fn installed() -> Value {
        json!({"status": "ready", "result": {"action": "updated"}})
    }
    /// Who has a wake-up waiting, taking it: the synchronization, Git, the database, the notices.
    fn wakes(hub: &PublicationHub) -> [bool; 4] {
        [
            hub.sync_requested().now_or_never().is_some(),
            hub.installed_for_git().now_or_never().is_some(),
            hub.installed_for_database().now_or_never().is_some(),
            hub.installed_for_notices().now_or_never().is_some(),
        ]
    }

    #[test]
    fn only_a_newly_installed_snapshot_wakes_its_publishers() {
        let hub = hub();
        for quiet in [
            json!({"status": "running", "started_at": "2026-01-01T00:00:00Z"}),
            json!({"status": "ready", "result": {"action": "unchanged"}}),
            json!({"status": "ready"}),
            json!({"status": "failed", "error": "Master CDN request failed"}),
            // The action alone does not count either.
            json!({"status": "running", "result": {"action": "updated"}}),
            json!({"status": "failed", "result": {"action": "updated"}}),
        ] {
            hub.record_update(quiet.clone());
            assert_eq!(wakes(&hub), [false; 4], "{quiet}");
            assert_eq!(hub.update_status(), quiet);
        }
        for update in [
            installed(),
            json!({"mode": "sync", "status": "ready", "result": {"action": "updated"}}),
        ] {
            hub.record_update(update.clone());
            assert_eq!(wakes(&hub), [false, true, true, true], "{update}");
            assert_eq!(hub.update_status(), update);
        }
        // What the publishers report themselves wakes nobody.
        hub.record_git(installed());
        hub.record_database(installed());
        assert_eq!(wakes(&hub), [false; 4]);
    }

    #[test]
    fn a_burst_before_the_workers_wait_leaves_one_wake_up_each() {
        let hub = hub();
        let hint = UpdateHint {
            scope: scope(),
            content_sha256: "a".repeat(64),
        };
        for _ in 0..3 {
            hub.record_update(installed());
            hub.request_sync(&hint).unwrap();
        }
        // A later report without a new snapshot does not take the wake-up back.
        hub.record_update(json!({"status": "ready", "result": {"action": "unchanged"}}));
        assert_eq!(wakes(&hub), [true; 4]);
        assert_eq!(wakes(&hub), [false; 4]);
    }

    #[tokio::test]
    async fn an_update_wakes_a_publisher_that_waits_already() {
        let hub = Arc::new(hub());
        let waiting = tokio::spawn({
            let hub = hub.clone();
            async move { hub.installed_for_git().await }
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        hub.record_update(installed());
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .unwrap()
            .unwrap();
        assert!(hub.installed_for_git().now_or_never().is_none());
    }

    #[test]
    fn a_sync_request_needs_a_consumer_and_its_scope() {
        let hint = |scope, content_sha256: &str| UpdateHint {
            scope,
            content_sha256: content_sha256.into(),
        };
        let hash = "0123456789abcdef".repeat(4);
        let hub = hub();
        let elsewhere = [
            Scope {
                region: Region::En,
                ..scope()
            },
            Scope {
                environment: "beta".into(),
                ..scope()
            },
            Scope {
                platform: Platform::Android,
                ..scope()
            },
        ];
        let mut wrong: Vec<_> = elsewhere.map(|scope| hint(scope, &hash)).into();
        wrong.extend([hint(scope(), &hash[1..]), hint(scope(), &"g".repeat(64))]);
        for hint in &wrong {
            assert!(matches!(
                hub.request_sync(hint),
                Err(AppError::InvalidRequest)
            ));
        }
        assert_eq!(wakes(&hub), [false; 4]);
        hub.request_sync(&hint(scope(), &hash)).unwrap();
        assert_eq!(wakes(&hub), [true, false, false, false]);

        let updating = PublicationHub::new(
            scope(),
            Workers {
                update: true,
                ..Default::default()
            },
        );
        assert!(matches!(
            updating.request_sync(&hint(scope(), &hash)),
            Err(AppError::MasterUnavailable)
        ));
        assert_eq!(wakes(&updating), [false; 4]);
    }

    #[test]
    fn a_status_starts_as_pending_only_for_a_worker_of_the_region() {
        let statuses = |workers| {
            let hub = PublicationHub::new(scope(), workers);
            [hub.update_status(), hub.git_status(), hub.database_status()]
                .map(|document| document["status"].as_str().unwrap().to_owned())
        };
        let none = Workers::default();
        assert_eq!(statuses(none), ["disabled"; 3]);
        assert_eq!(
            statuses(Workers {
                update: true,
                ..none
            }),
            ["pending", "disabled", "disabled"]
        );
        assert_eq!(
            statuses(Workers { sync: true, ..none }),
            ["pending", "disabled", "disabled"]
        );
        assert_eq!(
            statuses(Workers { git: true, ..none }),
            ["disabled", "pending", "disabled"]
        );
        assert_eq!(
            statuses(Workers {
                database: true,
                ..none
            }),
            ["disabled", "disabled", "pending"]
        );
    }
}
