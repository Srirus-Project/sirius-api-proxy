//! The running deployment, and what has to be true of it whichever releases it consists of.
use crate::{
    outside::{master_version, Outside},
    plan::{self, Postgres},
    service::{Release, Service},
};
use serde_json::json;
use sirius_client_auth::client_token;
use sirius_testkit::git::git_output;
use std::{
    fmt::Debug,
    future::Future,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::time::Instant;

/// More than two passes of every worker one after the other.
const LIMIT: Duration = Duration::from_secs(240);

pub struct Deployment {
    pub outside: Outside,
    pub publisher: Service,
    pub registry: Service,
    pub consumer: Service,
    root: PathBuf,
    second: String,
    /// The content of every published version, the first one first.
    contents: Vec<String>,
    /// The next event whose ranking nobody has asked for.
    event: usize,
    started: Instant,
}

/// Asks again until the answer is good, and answers what it was.
pub async fn until<T, F>(what: &str, mut ask: impl FnMut() -> F) -> T
where
    F: Future<Output = Result<T, String>>,
{
    let started = Instant::now();
    loop {
        match ask().await {
            Ok(answer) => return answer,
            Err(found) => assert!(started.elapsed() < LIMIT, "{what}: {found}"),
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}
/// `found`, when it is what it should be.
pub fn expect<T: PartialEq + Debug>(found: T, expected: T) -> Result<(), String> {
    match found == expected {
        true => Ok(()),
        false => Err(format!("{found:?} instead of {expected:?}")),
    }
}

impl Deployment {
    pub async fn prepare(root: &Path, postgres: u16, sdk: u16) -> Self {
        for remote in [plan::JP_REMOTE, plan::HK_REMOTE] {
            let git = Command::new("git")
                .args(["init", "--quiet", "--bare", "--initial-branch=main"])
                .arg(root.join(remote))
                .status();
            assert!(git.unwrap().success());
        }
        let outside = Outside::start(sdk).await;
        let plan = plan::plan(root, &outside, &Postgres { port: postgres }, sdk);
        let service = |name, arguments, configuration| {
            Service::new(name, root, arguments, configuration, &plan.environment)
        };
        Self {
            publisher: service("publisher", &[], &plan.publisher),
            registry: service(
                "registry",
                &["registry-serve", "registry.yaml"],
                &plan.registry,
            ),
            consumer: service("consumer", &[], &plan.consumer),
            outside,
            root: root.into(),
            second: plan.second,
            contents: Vec::new(),
            event: 100,
            started: Instant::now(),
        }
    }
    pub fn step(&self, title: &str) {
        println!("[{:>4} s] {title}", self.started.elapsed().as_secs());
    }
    pub fn passed(&self, what: &str) {
        println!("[{:>4} s]     {what}", self.started.elapsed().as_secs());
    }

    /// Replaces the program of the publisher and shows that the other release finds what was there.
    pub async fn replace_publisher(&mut self, old: &Release, new: &Release, to: &Release) {
        self.event += 1;
        let ranking = format!("/api/v1/hk/events/{}/rankings?ranks=1", self.event);
        let publisher = &self.publisher;
        let read = || async { publisher.read(&ranking, plan::HK_API).await };
        let answer = until("a ranking of HK", read).await;
        let calls = self.outside.hk_rankings();

        self.publisher.stop().await;
        self.ledger_reads_alike(old, new).await;
        self.publisher.start(to).await;
        // Both releases share the cache, so the other one has the answer without the game.
        let publisher = &self.publisher;
        let read = || async { publisher.read(&ranking, plan::HK_API).await };
        assert_eq!(until("the ranking after the change", read).await, answer);
        assert_eq!(self.outside.hk_rankings(), calls, "Redis had the ranking");
        self.passed("the cached ranking and the ledger are readable for both releases");
    }

    /// The Master data `number` has reached every place: the store of the publisher, its Git
    /// repository and database, the registry and the consumer. HK stays with the only one it has.
    pub async fn has_published(&mut self, number: usize) {
        let version = master_version(number);
        let content = until("the store of the publisher", || async {
            let path = "/api/v1/jp/master-data/manifest";
            let manifest = self.publisher.read(path, plan::JP_API).await?;
            expect(manifest["version"].as_str(), Some(&*version))?;
            Ok(manifest["content_sha256"].as_str().unwrap().to_owned())
        })
        .await;
        for (what, service, path, token) in [
            (
                "the database of the publisher",
                &self.publisher,
                "/api/v1/jp/master-data/database/manifest",
                plan::JP_API,
            ),
            (
                "the registry",
                &self.registry,
                "/api/v1/master-data/manifest",
                plan::REGISTRY,
            ),
            (
                "the consumer",
                &self.consumer,
                "/api/v1/master-data/manifest",
                plan::CONSUMER_API,
            ),
        ] {
            until(what, || async {
                let manifest = service.read(path, token).await?;
                expect(manifest["content_sha256"].as_str(), Some(&*content))?;
                expect(manifest["version"].as_str(), Some(&*version))
            })
            .await;
        }
        if self.contents.len() < number {
            self.contents.push(content);
        }
        assert_eq!(self.contents.len(), number);

        // One commit for each version, and none for another start or another release.
        for (remote, region, version, commits) in [
            (plan::JP_REMOTE, "jp", version.clone(), number),
            (plan::HK_REMOTE, "hk", "master-hk".to_owned(), 1),
        ] {
            let subject = format!("Sirius Master {region} {version}");
            until("the Git repository", || async {
                let log = git_output(&self.root.join(remote), &["log", "--format=%s", "main"]);
                let log = log.unwrap_or_default();
                expect(log.lines().next(), Some(&*subject))?;
                expect(log.lines().count(), commits)
            })
            .await;
        }
        self.has_kept_its_history(number).await;
        self.passed(&format!("{version} is everywhere"));
    }
    /// What an earlier release has written stays readable: the last snapshots in the store of the
    /// publisher, and all of them in the databases.
    async fn has_kept_its_history(&self, number: usize) {
        for (index, content) in self.contents.iter().enumerate() {
            let version = master_version(index + 1);
            let kept = index + plan::KEPT >= number;
            for (service, prefix, token, kept) in [
                (
                    &self.publisher,
                    "/api/v1/jp/master-data",
                    plan::JP_API,
                    kept,
                ),
                (
                    &self.publisher,
                    "/api/v1/jp/master-data/database",
                    plan::JP_API,
                    true,
                ),
                (&self.registry, "/api/v1/master-data", plan::REGISTRY, true),
            ] {
                let path = format!("{prefix}/by-hash/{content}/manifest");
                until("the history", || async {
                    let answer = service.get(&path, token).await.ok_or("no answer")?;
                    expect(answer.status, if kept { 200 } else { 404 })?;
                    match kept {
                        true => expect(answer.body["version"].as_str(), Some(&*version)),
                        false => Ok(()),
                    }
                })
                .await;
            }
        }
    }

    /// Public queries, client tokens, a peer call and the tables, through both API services.
    pub async fn serves(&self) {
        let ranking = |prefix: &str| format!("{prefix}/songs/1/rankings");
        let direct = until("a ranking of JP", || {
            let path = ranking("/api/v1/jp");
            async move { self.publisher.read(&path, plan::JP_API).await }
        })
        .await;
        // The consumer has no account. Only the publisher can answer this.
        let routed = until("a ranking through the peer", || {
            let path = ranking("/api/v1");
            async move { self.consumer.read(&path, plan::CONSUMER_API).await }
        })
        .await;
        assert_eq!(routed, direct);
        assert_eq!(routed["players"][0]["score"], 4321, "{routed}");

        let token = |user: &str, credential: &str| {
            let claims = json!({"uid": user, "credential": credential});
            client_token(plan::CLIENT_KEY.as_bytes(), json!({"alg": "HS256"}), claims)
        };
        for (user, credential, status) in [
            ("reader", "reader-credential", 200),
            ("reader", "another-credential", 401),
            // Known, but for no region.
            ("stranger", "stranger-credential", 403),
        ] {
            let token = token(user, credential);
            let path = ranking("/api/v1/jp");
            let answer = self.publisher.get_as_client(&path, &token).await.unwrap();
            assert_eq!(answer.status, status, "{user}: {answer:?}");
        }

        let version = master_version(self.contents.len());
        for (service, prefix, token) in [
            (&self.publisher, "/api/v1/jp", plan::JP_API),
            (&self.consumer, "/api/v1", plan::CONSUMER_API),
        ] {
            let table = format!("{prefix}/master-data/tables/MasterCard");
            let table = service.read(&table, token).await.unwrap();
            assert_eq!(table[0]["version"], version, "{table}");
        }

        // Profiles are never cached, so this needs an account that is logged in. Its session with the
        // SDK outlives a restart.
        until("a profile of HK", || async {
            let path = "/api/v1/hk/players/by-profile-id/9007199254740993";
            self.publisher.read(path, plan::HK_API).await
        })
        .await;
        let accounts = "/internal/v1/hk/accounts";
        let accounts = self.publisher.read(accounts, plan::HK_INTERNAL).await;
        let accounts = accounts.unwrap();
        let account = &accounts["accounts"][0];
        assert_eq!(account["sdk_session"], "valid", "{accounts}");
        assert_eq!(account["disabled"], false, "{accounts}");
        let snapshot = "/internal/v1/hk/resources/snapshot";
        let snapshot = self.publisher.read(snapshot, plan::HK_INTERNAL).await;
        let snapshot = snapshot.unwrap();
        let version = &snapshot["snapshot"]["resource_version"];
        assert_eq!(version, "1.0.0.104", "{snapshot}");
        self.passed("queries, client tokens, the peer and the tables work");
    }

    /// What a repetition would mean costs an account, an export or traffic.
    pub fn repeated_nothing(&self) {
        let logins = self.outside.sdk.count("/gapi/client/cache.login");
        assert_eq!(logins, 1, "every start has used the stored SDK session");
        let mut jobs = self.outside.accepted_jobs();
        let submitted = jobs.len();
        jobs.sort();
        jobs.dedup();
        assert_eq!((jobs.len(), submitted), (6, 6), "one job for each identity");
        for number in 1..=self.contents.len() {
            let version = master_version(number);
            let path = format!("/jp/master/{version}/MasterCard.bin");
            assert_eq!(self.outside.downloads(&path), 1, "{path}");
        }
        let hk = "/hk/master/master-hk/MasterCard.bin";
        assert_eq!(self.outside.downloads(hk), 1, "{hk}");
        self.passed("no login, export or download was repeated");
    }

    /// The new release with everything that 1.3.7 does not know.
    pub async fn new_settings_work(&mut self, new: &Release) {
        for (service, registry, public) in [
            (&mut self.publisher, false, "/api/v1/jp/master-data"),
            (&mut self.registry, true, "/api/v1/master-data/manifest"),
        ] {
            let mut configuration = service.configuration();
            for (_, change) in plan::new_settings(&self.second, registry) {
                plan::merge(&mut configuration, &change);
            }
            service.write("everything-new.yaml", &configuration);
            service.start_with(new, "everything-new.yaml").await;
            let health = service.read("/health/regions", "").await.unwrap();
            assert!(health["regions"]["jp"].is_object(), "{health}");
            let main = service.get("/metrics", plan::METRICS).await.unwrap();
            assert_eq!(main.status, 404, "the second address has the metrics");
            let public = service.get(public, "").await.unwrap();
            assert_eq!(public.status, 401, "{public:?}");

            let second = self.second.parse().unwrap();
            let get = |path: &'static str, token: &str| {
                crate::service::get(second, path, ("authorization", format!("Bearer {token}")))
            };
            let metrics = get("/metrics", plan::METRICS).await.unwrap();
            assert_eq!(metrics.status, 200, "{metrics:?}");
            let text = metrics.body.as_str().unwrap();
            assert!(text.contains("sirius_"), "{text}");
            if !registry {
                let path = "/internal/v1/jp/resources/snapshot";
                let snapshot = get(path, "resource-read-token").await.unwrap();
                assert_eq!(snapshot.status, 200, "{snapshot:?}");
                let notify = get(path, "master-notify-token").await.unwrap();
                assert_eq!(notify.status, 401, "{notify:?}");
            }
            service.stop().await;
        }
        self.passed("metrics, region health, narrow tokens and the second listener work");
    }
    /// 1.3.7 knows none of them. The API says which one is in its way, the registry does not.
    pub async fn old_release_refuses_new_settings(&self, old: &Release) {
        for (service, registry) in [(&self.publisher, false), (&self.registry, true)] {
            for (name, change) in plan::new_settings(&self.second, registry) {
                let mut configuration = service.configuration();
                plan::merge(&mut configuration, &change);
                let file = format!("only-{name}.yaml");
                service.write(&file, &configuration);
                let text = service.refusal(old, &file).await;
                let reason = match registry {
                    true => "invalid standalone registry configuration".to_owned(),
                    false => format!("unknown field `{name}`"),
                };
                assert!(text.contains(&reason), "{name}: {text}");
            }
        }
        self.passed("the old release refuses each of them and starts without them");
    }

    /// Both releases, in every step.
    pub fn logged_no_error(&self) {
        let services = [&self.publisher, &self.registry, &self.consumer];
        let events = services.map(Service::events).concat();
        assert!(!events.is_empty());
        for event in events {
            assert_ne!(event["level"], "ERROR", "{event}");
        }
        self.passed("no service has logged an error");
    }
}
