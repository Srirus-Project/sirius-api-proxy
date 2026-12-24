//! The ledger of the asset dispatcher, through every state that one release leaves to the other.
use crate::{
    deployment::{expect, until, Deployment},
    outside::resource_version,
    plan::JP_INTERNAL,
    service::Release,
};
use serde_json::{json, Value};

/// In the directory of the publisher.
const STATE: &str = "data/jp/dispatch";
const ROUTES: &str = "/internal/v1/jp/asset-dispatch";

/// One delivery: its key in the ledger and its state there.
#[derive(Debug)]
struct Delivery {
    key: String,
    state: Value,
}

impl Deployment {
    /// The deliveries of these resources that the working ledger has.
    async fn deliveries(&self, number: usize) -> Result<Vec<Delivery>, String> {
        let page = format!("{ROUTES}/entries");
        let page = self.publisher.read(&page, JP_INTERNAL).await?;
        let entries = page["entries"].as_array().unwrap().iter();
        let version = resource_version(number);
        let entries = entries.filter(|it| it["entry"]["identity"]["resource_version"] == *version);
        let deliveries = entries.map(|it| Delivery {
            key: it["key"].as_str().unwrap().into(),
            state: it["entry"]["state"].clone(),
        });
        Ok(deliveries.collect())
    }
    /// Waits until the delivery of these resources is in this state.
    async fn delivery(&self, number: usize, state: &str) -> Delivery {
        until(&format!("the resources {number}"), || async {
            let mut deliveries = self.deliveries(number).await?;
            match deliveries.pop() {
                Some(it) if deliveries.is_empty() && it.state["state"] == state => Ok(it),
                it => Err(format!("{it:?} instead of {state}")),
            }
        })
        .await
    }
    async fn accepts_job(&self, number: usize) {
        until("the updater", || async {
            expect(self.outside.accepted_jobs().len(), number)
        })
        .await;
    }

    /// Everything that 1.3.7 can leave behind: a completed and archived delivery, a completed one, and
    /// two versions of the same target that wait for a busy updater.
    pub async fn fills_the_ledger(&self) {
        let first = self.finishes_delivery(1).await;
        let archive = format!("{ROUTES}/entries/{}/archive", first.key);
        let job = json!({"job_id": first.state["job_id"]});
        let archived = self.publisher.post(&archive, JP_INTERNAL, job).await;
        assert_eq!(archived.status, 200, "{archived:?}");
        self.outside.announce_resources(2);
        self.finishes_delivery(2).await;

        self.outside.updater_is_busy(true);
        self.outside.announce_resources(3);
        self.delivery(3, "pending").await;
        self.outside.announce_resources(4);
        self.delivery(4, "pending").await;
        self.delivery(3, "pending").await;
        self.passed("the ledger has archived, completed and several waiting deliveries");
    }
    /// The updater accepts the job number `number` for these resources and does it.
    async fn finishes_delivery(&self, number: usize) -> Delivery {
        self.accepts_job(number).await;
        self.outside.complete_job(number - 1, number);
        self.delivery(number, "completed").await
    }

    /// Of the versions that wait only the current one is worth a job.
    pub async fn replaces_what_nobody_has_accepted(&self) {
        until("the waiting deliveries", || async {
            expect(self.deliveries(3).await?.len(), 0)?;
            expect(self.deliveries(4).await?.len(), 1)
        })
        .await;
        self.outside.updater_is_busy(false);
        self.accepts_job(3).await;
        self.delivery(4, "submitted").await;
        self.passed("the new release has dropped the outdated delivery that 1.3.7 left");
    }
    /// The job for the resources 4 runs when the game has 5 already.
    pub async fn supersedes_an_accepted_job(&self) {
        self.outside.announce_resources(5);
        self.accepts_job(4).await;
        self.outside.complete_job(2, 5);
        self.outside.complete_job(3, 5);
        self.delivery(5, "completed").await;
        let outdated = self.delivery(4, "failed").await;
        assert_eq!(outdated.state["code"], "superseded", "{outdated:?}");
        assert!(outdated.state["job_id"].is_string(), "{outdated:?}");
        let status = format!("{ROUTES}/status");
        let status = self.publisher.read(&status, JP_INTERNAL).await.unwrap();
        assert_eq!(status["failed_by_code"], json!({"superseded": 1}));
        self.passed("the ledger has a superseded delivery");
    }
    /// The updater accepts a job that is still queued at the rollback.
    pub async fn leaves_a_job_with_the_updater(&self) {
        self.outside.announce_resources(6);
        self.accepts_job(5).await;
        self.delivery(6, "submitted").await;
        self.passed("a job for the resources 6 waits in the updater");
    }

    /// 1.3.7 opens the ledger with the code that it does not know, finishes the job that the new
    /// release has submitted, and dispatches what comes after it.
    pub async fn old_release_goes_on_with_the_ledger(&self) {
        let status = format!("{ROUTES}/status");
        let status = self.publisher.read(&status, JP_INTERNAL).await.unwrap();
        assert_eq!(status["failed_by_code"], json!({"other": 1}), "{status}");
        let outdated = self.delivery(4, "failed").await;
        assert_eq!(outdated.state["code"], "superseded", "{outdated:?}");
        self.delivery(6, "submitted").await;
        self.outside.complete_job(4, 6);
        self.delivery(6, "completed").await;
        assert_eq!(self.outside.accepted_jobs().len(), 5);
        self.outside.announce_resources(7);
        self.accepts_job(6).await;
        self.outside.complete_job(5, 7);
        self.delivery(7, "completed").await;
        self.passed("the old release has finished and continued the deliveries of the new one");
    }

    /// The commands of both releases print the same about the stopped ledger, also about what is
    /// archived.
    pub async fn ledger_reads_alike(&self, old: &Release, new: &Release) {
        let read = |release, arguments: Vec<String>| async move {
            let arguments: Vec<_> = arguments.iter().map(String::as_str).collect();
            self.publisher.command_output(release, &arguments).await
        };
        let status = || vec!["asset-dispatch-status".to_owned(), STATE.to_owned()];
        let entries = read(old, status()).await;
        assert_eq!(read(new, status()).await, entries);
        let mut keys: Vec<String> = entries.as_object().unwrap().keys().cloned().collect();
        let archive = self.publisher.path(STATE).join("completed");
        for file in std::fs::read_dir(archive).unwrap() {
            let name = file.unwrap().file_name().into_string().unwrap();
            keys.push(name.trim_end_matches(".json").to_owned());
        }
        assert!(keys.len() > entries.as_object().unwrap().len());
        for key in keys {
            let entry = || vec!["asset-dispatch-entry".into(), STATE.into(), key.clone()];
            let found = read(old, entry()).await;
            assert!(found.is_object(), "{key}: {found}");
            assert_eq!(read(new, entry()).await, found);
        }
    }
}
