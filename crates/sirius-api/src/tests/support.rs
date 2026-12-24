//! Regions for the tests of this crate, what they are built from, and the fakes they talk to.

use crate::{fixtures::ServedRegion, peer, ClientAuth, Settings};
use axum::Router;
use serde_json::json;
use sirius_core::{region::Region, scope::Scope};
use sirius_game::{fixtures, AccountConfig, GameClient, GameSettings};
use sirius_http::{access_log::AccessLog, error::json_client_errors};
use sirius_internal::executor::LocalExecutor;
use sirius_master::{admission::Gate, retention::Retention};
use sirius_master_pipeline::{
    database_stage,
    fixtures::{notification_policy, sync_policy},
    hub::{PublicationHub, Workers},
    notify,
    sync::{self, Syncer},
};
use sirius_testkit::{env::TempEnv, paths::protocol_directory, postgres};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) use sirius_client_auth::client_token;
pub(super) use sirius_master::fixtures::*;
pub(super) use sirius_testkit::{
    game_server::*, http::*, locks::*, peer::*, protocol::*, replies::*,
};

/// What an operator configures of a region, as far as its routes depend on it.
#[derive(Clone)]
pub(super) struct Config {
    pub game: GameSettings,
    pub node_routing: Option<sirius_routing::Config>,
    pub client_auth: Option<sirius_client_auth::Config>,
    pub master_directory: Option<PathBuf>,
    pub master_database: Option<database_stage::Config>,
    pub master_sync: Option<sync::Config>,
}
impl Config {
    fn new(game: GameSettings) -> Self {
        Self {
            game,
            node_routing: None,
            client_auth: None,
            master_directory: None,
            master_database: None,
            master_sync: None,
        }
    }
    pub fn scope(&self) -> Scope {
        Scope {
            region: self.game.region,
            environment: self.game.environment.clone(),
            platform: self.game.platform,
        }
    }
    fn workers(&self) -> Workers {
        Workers {
            sync: self.master_sync.is_some(),
            database: self.master_database.is_some(),
            ..Default::default()
        }
    }
    fn settings(&self) -> Settings {
        let routing = self.node_routing.clone();
        let client_auth = self.client_auth.clone();
        let database = self.master_database.as_ref();
        Settings {
            scope: self.scope(),
            routing: routing.map(|policy| sirius_routing::Settings {
                region: self.game.region,
                tokens: policy.tokens().unwrap(),
                policy,
            }),
            client_auth: client_auth.map(|policy| ClientAuth {
                policy,
                protected: Vec::new(),
            }),
            master_directory: self.master_directory.clone(),
            master_database: database.map(|policy| policy.connection.clone()),
        }
    }
}

/// JP without an account.
pub(super) fn config() -> Config {
    let key = TempEnv::new("SIRIUS_TEST_CDN", "fixture-cdn-secret").keep();
    Config::new(fixtures::jp(protocol_directory("jp"), key))
}
/// A Global region without an account.
pub(super) fn global_config(region: Region) -> Config {
    Config::new(fixtures::global(region, protocol_directory("global")))
}
/// The one account that has its variables in the settings themselves.
pub(super) fn account_config() -> Config {
    let mut c = config();
    c.game.player_id_env = Some(TempEnv::new("SIRIUS_RANK_ID", "ranking-account").keep());
    c.game.player_credential_env =
        Some(TempEnv::new("SIRIUS_RANK_SECRET", "ranking-secret").keep());
    c
}
pub(super) fn pool_config() -> Config {
    let mut c = config();
    for name in ["one", "two"] {
        let id = TempEnv::new("SIRIUS_POOL_ID", format!("player-{name}")).keep();
        let key = TempEnv::new("SIRIUS_POOL_KEY", format!("secret-{name}")).keep();
        c.game.accounts.push(AccountConfig {
            name: name.into(),
            player_id_env: Some(id),
            credential_env: Some(key),
            credentials_file: None,
            global_identity_file: None,
        });
    }
    c
}
pub(super) fn single_account_config() -> Config {
    let mut c = pool_config();
    c.game.accounts.truncate(1);
    c
}
pub(super) fn strict_single_account_config() -> Config {
    let mut c = single_account_config();
    c.game.account_pool.failure_threshold = 1;
    c.game.account_pool.cooldown_seconds = 60;
    c
}

pub(super) fn client(f: &Fixture, cfg: Config) -> Arc<GameClient> {
    let mut game = cfg.game;
    game.endpoint = f.url.clone();
    GameClient::for_test(game)
}
/// A region with the client of [`client`].
pub(super) fn api_region(f: &Fixture, cfg: Config) -> ServedRegion {
    region_around(&cfg, client(f, cfg.clone()))
}
/// A region that contacts no game in the test.
pub(super) fn idle_region(cfg: &Config) -> ServedRegion {
    region_around(cfg, idle_client(cfg))
}
pub(super) fn idle_client(cfg: &Config) -> Arc<GameClient> {
    GameClient::new(cfg.game.clone()).unwrap()
}
/// A region around a client that the test uses on its own, too.
pub(super) fn region_around(cfg: &Config, client: Arc<GameClient>) -> ServedRegion {
    region_with_gate(cfg, client, Gate::tables())
}
/// The same with a gate for Master tables that the test holds.
pub(super) fn region_with_gate(
    cfg: &Config,
    client: Arc<GameClient>,
    tables: Gate,
) -> ServedRegion {
    ServedRegion::new(cfg.settings(), cfg.workers(), client, tables).unwrap()
}

/// A region that installs what the owner at `origin` publishes.
pub(super) fn master_sync_config(origin: String, output: PathBuf) -> Config {
    let token = TempEnv::new("SIRIUS_MASTER_SYNC_TEST", "owner-read").keep();
    let mut c = config();
    c.master_directory = Some(output);
    c.master_sync = Some(sync_policy(origin, token));
    c
}
/// The hub of a region whose workers a test runs without its routes.
pub(super) fn publication_hub(cfg: &Config) -> Arc<PublicationHub> {
    Arc::new(PublicationHub::new(cfg.scope(), cfg.workers()))
}
pub(super) fn region_syncer(cfg: &Config, hub: Arc<PublicationHub>) -> Arc<Syncer> {
    let directory = cfg.master_directory.clone().unwrap();
    syncer(cfg.master_sync.clone().unwrap(), directory, None, Some(hub))
}
pub(super) fn syncer(
    policy: sync::Config,
    directory: PathBuf,
    retention: Option<Retention>,
    hub: Option<Arc<PublicationHub>>,
) -> Arc<Syncer> {
    let settings = sync::Settings {
        token: policy.token().unwrap(),
        policy,
        scope: registry_scope(),
        directory,
        retention,
    };
    Syncer::new(settings, hub).unwrap()
}
/// Tells the consumer at `origin` about the snapshots of a region.
pub(super) fn region_notifier(
    cfg: &Config,
    origin: String,
    hub: Arc<PublicationHub>,
) -> notify::Worker {
    let token = TempEnv::new("SIRIUS_NOTIFY_TEST", "consumer-admin").keep();
    let policy = notification_policy(origin, token);
    let settings = notify::Settings {
        scope: cfg.scope(),
        directory: cfg.master_directory.clone().unwrap(),
        tokens: policy.tokens().unwrap(),
        policy,
    };
    notify::Worker::new(settings, hub).unwrap()
}
pub(super) fn region_database_worker(
    cfg: &Config,
    hub: Arc<PublicationHub>,
) -> database_stage::Worker {
    let settings = database_stage::Settings {
        policy: cfg.master_database.clone().unwrap(),
        scope: cfg.scope(),
        directory: cfg.master_directory.clone().unwrap(),
    };
    database_stage::Worker::new(settings, hub).unwrap()
}

/// Valid settings for tests that reach no server or name another port.
pub(super) fn master_database_config() -> sirius_master_db::Config {
    sirius_master_db::fixtures::local_config(
        postgres::DATABASE,
        postgres::USER,
        postgres::PASSWORD_ENV,
    )
}
/// The server of the ignored tests.
pub(super) fn test_database() -> sirius_master_db::Config {
    let mut config = master_database_config();
    config.port = postgres::port();
    config
}

pub(super) const CLIENT_KEY: &str = "client-signing-key-0123456789abcdef";

/// Checks tokens against the server of the ignored tests, or against nothing on another port.
pub(super) fn client_auth_config(port: u16) -> sirius_client_auth::Config {
    let password =
        std::env::var(postgres::PASSWORD_ENV).unwrap_or_else(|_| "unused-db-pass".into());
    sirius_client_auth::fixtures::local_config(
        TempEnv::new("SIRIUS_CLIENT_KEY", CLIENT_KEY).keep(),
        port,
        postgres::DATABASE,
        postgres::USER,
        TempEnv::new("SIRIUS_CLIENT_DB", password).keep(),
    )
}

pub(super) fn routing_target(
    name: &str,
    origin: String,
    priority: i32,
) -> sirius_routing::TargetConfig {
    let token_env = TempEnv::new("SIRIUS_ROUTING_TEST", "node-secret").keep();
    sirius_routing::fixtures::target(name, origin, priority, token_env)
}
/// A query that no node of the test has asked for.
pub(super) fn outgoing_peer_request() -> sirius_internal::peer::Request {
    let node = GameClient::new(config().game).unwrap();
    let request = peer_request(node.identity().unwrap(), json!({"type":"version"}));
    serde_json::from_value(request).unwrap()
}
/// The peer route as a service offers it: the access log inside, `json_client_errors` outside.
pub(super) fn peer_executor_app(c: Arc<GameClient>, directory: &Path) -> Router {
    let path = directory.join("access.log");
    let output = json!({"type": "file", "path": path, "rotation": "never"});
    let log = serde_json::from_value(json!({"output": output})).unwrap();
    let routes = peer::router(c, "/internal/v1/peer", "peer".into());
    json_client_errors(AccessLog::new(log).unwrap().wrap(routes))
}
