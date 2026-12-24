//! A region for the workers: its hub, the settings of its updater and what its game announces.

use crate::{
    fixtures::update_policy,
    hub::{PublicationHub, Workers},
    target::{MasterTarget, MasterTargetSource, TargetError},
    update::{MasterUpdateConfig, MasterUpdater, Settings},
};
use sirius_core::{future::BoxFuture, region::Region};
use sirius_master::fixtures::{master_fixture, registry_scope, remote_master_manifest};
use sirius_testkit::{
    cdn::{cdn_fixture, cdn_reply},
    env::{master_key_env, TempEnv},
    game_server::Fixture,
};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, Mutex},
};

/// The hub of a region that updates and publishes.
pub(super) fn hub() -> Arc<PublicationHub> {
    let workers = Workers {
        update: true,
        sync: false,
        git: true,
        database: true,
    };
    Arc::new(PublicationHub::new(registry_scope(), workers))
}

/// An updater of JP that reads the CDN with a password.
pub(super) fn update_settings(cdn_root: &str, directory: &Path) -> Settings {
    let user = TempEnv::new("SIRIUS_UPDATE_USER", "fixture-user").keep();
    settings(
        Region::Jp,
        update_policy(Some(user), master_key_env()),
        cdn_root,
        directory,
    )
}
/// An updater of EN that reads the CDN without one.
pub(super) fn anonymous_update_settings(cdn_root: &str, directory: &Path) -> Settings {
    settings(
        Region::En,
        update_policy(None, master_key_env()),
        cdn_root,
        directory,
    )
}
fn settings(
    region: Region,
    policy: MasterUpdateConfig,
    cdn_root: &str,
    directory: &Path,
) -> Settings {
    Settings {
        region,
        directory: directory.into(),
        secrets: policy.secrets().unwrap(),
        cdn_root: cdn_root.into(),
        cdn_credential: policy.username_env.is_some(),
        policy,
        retention: None,
        user_agent: "sirius-test/1.0",
    }
}

pub(super) type Announcement = Result<MasterTarget, TargetError>;

/// Makes these announcements, one for each question.
struct Script(Mutex<VecDeque<Announcement>>);
impl MasterTargetSource for Script {
    fn current(&self) -> BoxFuture<'_, Announcement> {
        let next = self.0.lock().unwrap().pop_front();
        Box::pin(async { next.expect("one question more than announcements") })
    }
}
pub(super) fn script(announcements: Vec<Announcement>) -> Box<dyn MasterTargetSource> {
    Box::new(Script(Mutex::new(announcements.into())))
}
pub(super) fn updater(
    settings: Settings,
    announcements: Vec<Announcement>,
) -> (Arc<MasterUpdater>, Arc<PublicationHub>) {
    let hub = hub();
    let updater = MasterUpdater::new(settings, script(announcements), hub.clone()).unwrap();
    (updater, hub)
}

/// The version that [`cdn`] has, below `root` and without an asset version.
pub(super) fn announced(root: &str, password: Option<&str>) -> MasterTarget {
    MasterTarget {
        version: "master-fixture".into(),
        resource_version: None,
        root: root.into(),
        password: password.map(Into::into),
    }
}
/// The same for the updater of [`update_settings`].
pub(super) fn with_password(root: &str) -> MasterTarget {
    announced(root, Some("fixture-cdn-secret"))
}
/// A CDN that hands out one version once.
pub(super) async fn cdn() -> Fixture {
    cdn_fixture(vec![
        cdn_reply(remote_master_manifest()),
        cdn_reply(master_fixture().2.to_vec()),
    ])
    .await
}
