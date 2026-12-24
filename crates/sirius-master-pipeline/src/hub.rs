//! Where the Master workers of one region meet: what each of them reports, and who wakes whom.
use crate::status::{Latest, Report, Tally};
use serde_json::{json, Value};
use sirius_core::{error::AppError, scope::Scope};
use sirius_internal::hint::UpdateHint;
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

/// A worker that reports to the hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Worker {
    Update,
    Sync,
    Git,
    Database,
}
impl Worker {
    /// As the log, the metrics and the documents about the health call it: the name of its section in
    /// the configuration.
    pub fn name(self) -> &'static str {
        match self {
            Self::Update => "master_update",
            Self::Sync => "master_sync",
            Self::Git => "master_git",
            Self::Database => "master_database",
        }
    }
}

/// What is known about a worker before it reports.
fn unreported(present: bool) -> Latest<Report> {
    let status = if present { "pending" } else { "disabled" };
    Latest::new(Report {
        document: json!({"status": status}),
        tally: Tally::default(),
    })
}

/// Created once for a region and shared by its workers and its routes.
///
/// A wake-up is remembered until its worker waits for it, also when the worker has not started
/// yet, and any number of them before that count as one: the worker always reads the newest
/// snapshot, so there is nothing to queue.
pub struct PublicationHub {
    scope: Scope,
    workers: Workers,
    update: Latest<Report>,
    git: Latest<Report>,
    database: Latest<Report>,
    sync_requested: Notify,
    installed_for_git: Notify,
    installed_for_database: Notify,
    installed_for_notices: Notify,
}
impl PublicationHub {
    pub fn new(scope: Scope, workers: Workers) -> Self {
        Self {
            scope,
            workers,
            // A region has at most one of the two that install snapshots.
            update: unreported(workers.update || workers.sync),
            git: unreported(workers.git),
            database: unreported(workers.database),
            sync_requested: Notify::new(),
            installed_for_git: Notify::new(),
            installed_for_database: Notify::new(),
            installed_for_notices: Notify::new(),
        }
    }

    /// What the snapshots of this region are for.
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    /// Takes the report of the updater or of the synchronization.
    pub(crate) fn record_update(&self, report: Report) {
        self.update.set(report);
    }
    /// There is a new snapshot: wakes everyone who publishes it.
    pub(crate) fn snapshot_installed(&self) {
        self.installed_for_notices.notify_one();
        self.installed_for_git.notify_one();
        self.installed_for_database.notify_one();
    }
    pub fn update_status(&self) -> Value {
        self.update.get().document
    }
    pub(crate) fn record_git(&self, report: Report) {
        self.git.set(report);
    }
    pub fn git_status(&self) -> Value {
        self.git.get().document
    }
    pub(crate) fn record_database(&self, report: Report) {
        self.database.set(report);
    }
    pub fn database_status(&self) -> Value {
        self.database.get().document
    }

    /// How far each worker of the region has come. Those that it does not have are not there.
    pub fn tallies(&self) -> impl Iterator<Item = (Worker, Tally)> + '_ {
        let Workers {
            update,
            sync,
            git,
            database,
        } = self.workers;
        let all = [
            (update, Worker::Update, &self.update),
            (sync, Worker::Sync, &self.update),
            (git, Worker::Git, &self.git),
            (database, Worker::Database, &self.database),
        ];
        let present = all.into_iter().filter(|(present, ..)| *present);
        present.map(|(_, worker, report)| (worker, report.get().tally))
    }

    /// Takes the announcement of an owner. It only wakes the synchronization, which fetches and
    /// verifies the manifest itself.
    pub fn request_sync(&self, hint: &UpdateHint) -> Result<(), AppError> {
        if !self.workers.sync {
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
    pub(crate) async fn sync_requested(&self) {
        self.sync_requested.notified().await;
    }
    /// Waits until there is a snapshot for the Git publisher.
    pub(crate) async fn installed_for_git(&self) {
        self.installed_for_git.notified().await;
    }
    /// Waits until there is a snapshot for the database publisher.
    pub(crate) async fn installed_for_database(&self) {
        self.installed_for_database.notified().await;
    }
    /// Waits until there is a snapshot to announce to consumers.
    pub(crate) async fn installed_for_notices(&self) {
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
    fn report(document: Value) -> Report {
        Report {
            document,
            tally: Tally::default(),
        }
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
        // What a document says is for operators. Only the installation itself wakes somebody.
        for document in [
            json!({"status": "running", "started_at": "2026-01-01T00:00:00Z"}),
            json!({"status": "ready", "result": {"action": "unchanged"}}),
            json!({"status": "ready"}),
            json!({"status": "failed", "error": "Master CDN request failed"}),
            json!({"status": "running", "result": {"action": "updated"}}),
            json!({"status": "failed", "result": {"action": "updated"}}),
            json!({"status": "ready", "result": {"action": "updated"}}),
        ] {
            hub.record_update(report(document.clone()));
            assert_eq!(wakes(&hub), [false; 4], "{document}");
            assert_eq!(hub.update_status(), document);
            // What the publishers report themselves wakes nobody either.
            hub.record_git(report(document.clone()));
            hub.record_database(report(document));
            assert_eq!(wakes(&hub), [false; 4]);
        }
        hub.snapshot_installed();
        assert_eq!(wakes(&hub), [false, true, true, true]);
    }

    #[test]
    fn a_burst_before_the_workers_wait_leaves_one_wake_up_each() {
        let hub = hub();
        let hint = UpdateHint {
            scope: scope(),
            content_sha256: "a".repeat(64),
        };
        for _ in 0..3 {
            hub.snapshot_installed();
            hub.request_sync(&hint).unwrap();
        }
        // A later report without a new snapshot does not take the wake-up back.
        hub.record_update(report(json!({"status": "ready"})));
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
        hub.snapshot_installed();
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

    #[test]
    fn only_the_workers_of_the_region_have_a_tally() {
        let tallies = |workers| {
            let hub = PublicationHub::new(scope(), workers);
            let failed = |consecutive_failures| Report {
                document: json!({"status":"failed"}),
                tally: Tally {
                    consecutive_failures,
                    last_success_at: None,
                },
            };
            hub.record_update(failed(1));
            hub.record_git(failed(2));
            hub.record_database(failed(3));
            let tallies = hub.tallies();
            Vec::from_iter(tallies.map(|(worker, tally)| (worker, tally.consecutive_failures)))
        };
        let none = Workers::default();
        assert_eq!(tallies(none), []);
        let update = Workers {
            update: true,
            git: true,
            ..none
        };
        assert_eq!(tallies(update), [(Worker::Update, 1), (Worker::Git, 2)]);
        let sync = Workers {
            sync: true,
            database: true,
            ..none
        };
        assert_eq!(tallies(sync), [(Worker::Sync, 1), (Worker::Database, 3)]);
    }
}
