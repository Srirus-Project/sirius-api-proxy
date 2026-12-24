//! Which credentials may be the same.

use crate::config::{
    credentials,
    fixtures::{
        client_auth_config, master_database_config, master_sync_settings, notification_policy,
        publication_hub, regional_config, routing_target,
    },
    Config,
};
use sirius_client_auth::Authenticator;
use sirius_core::{error::AppError, region::Region};
use sirius_dispatch::fixtures::NoSnapshots;
use sirius_game::{LoginConfig, ResourceSnapshotConfig};
use sirius_http::metrics;
use sirius_master_pipeline::{database_stage, git_stage, notify, update::MasterUpdateConfig};
use sirius_net::download::Network;
use sirius_routing::{fixtures::FakeExecutor, QueryService};
use sirius_testkit::env::TempEnv;
use std::{collections::BTreeMap, sync::Arc};

/// The pairs that share a secret, one row for each credential and one column for each of those
/// above it. `+` is accepted, a letter names the rule that refuses it. Recorded before the rules came
/// together in one module. No rule looks at the last four: their rows record a gap, not a decision.
const SHARED: &str = "\
jp api
jp internal           a
jp peer               pp
jp cdn                ++p
jp game proxy         ++++
jp other node         nn+n+
jp updater            uuuu+n
jp account            ++p++n+
jp client signing key kkkkkkkk
jp client database    ssssssssk
jp cdn proxy          ++++++++ks
jp cdn user           ++++++++ks+
jp master key         ++++++++ks++
jp master iv          ++++++++ks+++
jp consumer           cccccccc++cccc
jp database           dddddddd++ddddd
jp git                gggggggg++gggggd
jp git proxy          +++++++++++++++d+
hk api                +ap++nu+++++++cdg+
hk internal           a+p++nu+++++++cdg+a
hk peer               pppp+nup++++++cdg+pp
hk cdn                ++p++nu+++++++cdg+++p
hk game proxy         ++++++++++++++cdg+++++
hk other node         nnnn+nnn++++++cdg+nn+n+
hk updater            uuuu+n++++++++cdg+uuuu+n
hk owner              +ooo+ooo++++++cdg++ooo+oo
hk consumer           cccccccc++cccccdg+cccccccc
hk database           dddddddd++ddddd+ddddddddddd
hk git                gggggggg++gggggdg+gggggggggd
hk git proxy          +++++++++++++++d+++++++++++d+
hk sdk key            ++++++++++++++++++++++++++++++
hk cache              +++++++++++++++++++++++++++++++
hk snapshot user      ++++++++++++++++++++++++++++++++
hk snapshot proxy     +++++++++++++++++++++++++++++++++
";
/// The letters of [`SHARED`] with what an operator reads.
const RULES: [(char, &str); 10] = [
    ('a', "API and internal tokens must be distinct across all regions"),
    ('p', "peer tokens must be region-scoped and distinct from API/internal/game/CDN credentials"),
    ('u', "asset updater token must be distinct from API/internal/CDN credentials"),
    ('n', "outgoing peer tokens must be region scoped and distinct from administrative/game/CDN/updater credentials"),
    ('o', "Master owner read token must be distinct from administrative/peer/game/CDN/updater credentials"),
    ('c', "Master notification tokens must be region-scoped and distinct from local API/internal/peer/game/CDN/sync/updater credentials"),
    ('g', "Master Git credentials must be distinct from all other service scopes"),
    ('d', "Master database password must be distinct from API/game/CDN/peer/notification/Git credentials"),
    ('k', "client token signing key must be at least 32 bytes and distinct from other credentials"),
    ('s', "invalid client authorization configuration"),
];
/// Where the secret stands in the content of a variable.
#[derive(Clone, Copy)]
enum Form {
    Plain,
    /// The header line that Git sends.
    Header,
    /// The URL of a service that takes the secret as a password. This is what precedes it.
    Url(&'static str),
}
/// One credential of the deployment below.
struct Credential {
    /// The region and the purpose.
    name: String,
    variable: String,
    form: Form,
}
impl Credential {
    /// 64 hexadecimal digits are a valid secret everywhere, also as a Master key.
    fn own_secret(&self) -> String {
        sirius_core::digest::digest(self.name.as_bytes())
    }
    fn set(&self, secret: &str) {
        let content = match self.form {
            Form::Plain => secret.to_owned(),
            Form::Header => format!("Authorization: Bearer {secret}"),
            Form::Url(start) => format!("{start}{secret}@service.example.invalid:8080"),
        };
        std::env::set_var(&self.variable, content);
    }
}

/// JP, which installs from the CDN, and HK, which installs from an owner. Between them they have every
/// credential that a configuration can name a variable for.
fn every_credential(root: &std::path::Path) -> (Vec<Config>, Vec<Credential>) {
    let mut credentials = Vec::new();
    let configs = [Region::Jp, Region::Hk].map(|region| {
        let mut variable = |purpose: &str, form| {
            let name = format!("{} {purpose}", region.name());
            let variable = TempEnv::new("SIRIUS_CREDENTIAL", "").keep();
            let credential = Credential {
                name,
                variable: variable.clone(),
                form,
            };
            credential.set(&credential.own_secret());
            credentials.push(credential);
            variable
        };
        let mut plain = |purpose: &str| variable(purpose, Form::Plain);
        let mut c = regional_config(region);
        c.api_token_env = plain("api");
        c.internal_token_env = plain("internal");
        c.peer_token_env = Some(plain("peer"));
        c.cdn_credential_env = BTreeMap::from([(c.default_cdn_root.clone(), plain("cdn"))]);
        c.upstream.proxy_url_env =
            Some(TempEnv::new("SIRIUS_CREDENTIAL_PROXY", "http://127.0.0.1:9").keep());
        c.upstream.proxy_authorization_env = Some(plain("game proxy"));
        let mut target = routing_target("other", "http://127.0.0.1:9".into(), 1);
        target.token_env = plain("other node");
        c.node_routing = Some(sirius_routing::Config {
            targets: vec![target],
            ..Default::default()
        });
        c.asset_dispatch = Some(sirius_dispatch::config::Config {
            state_directory: root.join(region.name()).join("outbox"),
            interval_seconds: 10,
            request_timeout_ms: 1000,
            history_capacity: 100,
            targets: vec![sirius_dispatch::config::Target {
                user_agent: None,
                origin: "http://127.0.0.1:9".into(),
                token_env: plain("updater"),
                allow_http: true,
                profile: "full".into(),
                profile_revision: "1".into(),
                require_full_catalog: true,
                require_full_export: true,
                require_publication: false,
            }],
        });
        c.master_directory = Some(root.join(region.name()).join("master"));
        if region == Region::Jp {
            c.accounts.push(sirius_game::AccountConfig {
                name: "one".into(),
                player_id_env: Some(TempEnv::new("SIRIUS_CREDENTIAL_PLAYER", "player").keep()),
                credential_env: Some(plain("account")),
                credentials_file: None,
                global_identity_file: None,
            });
            let mut auth = client_auth_config(9);
            auth.signing_key_env = plain("client signing key");
            auth.database.password_env = plain("client database");
            c.client_auth = Some(auth);
            let network = Network {
                proxy_url_env: c.upstream.proxy_url_env.clone(),
                proxy_authorization_env: Some(plain("cdn proxy")),
                ..Default::default()
            };
            c.master_update = Some(MasterUpdateConfig {
                network,
                cdn_authorization: Default::default(),
                username_env: Some(plain("cdn user")),
                key_hex_env: plain("master key"),
                iv_hex_env: plain("master iv"),
                interval_seconds: 60,
            });
        } else {
            let mut owner = master_sync_settings("http://127.0.0.1:9".into());
            owner.token_env = plain("owner");
            c.master_sync = Some(owner);
        }
        let mut consumers = notification_policy("http://127.0.0.1:9".into());
        consumers.targets[0].token_env = plain("consumer");
        c.master_notify = Some(consumers);
        let mut connection = master_database_config();
        connection.password_env = plain("database");
        c.master_database = Some(database_stage::Config {
            connection,
            interval_seconds: 60,
        });
        c.master_git = Some(git_stage::Config {
            layout: Default::default(),
            branch: sirius_master_git::DEFAULT_BRANCH.into(),
            commit: Default::default(),
            state_directory: root.join(region.name()).join("git"),
            interval_seconds: 10,
            timeout_seconds: 120,
            remote: Some(sirius_master_git::Remote {
                url: format!("https://git.example.invalid/{}.git", region.name()),
                authorization_env: Some(variable("git", Form::Header)),
                proxy_url_env: Some(variable("git proxy", Form::Url("http://git:"))),
                allow_file: false,
                allow_http: false,
            }),
        });
        if region == Region::Hk {
            c.global_login = Some(LoginConfig {
                sdk_app_key_env: variable("sdk key", Form::Plain),
                ..Default::default()
            });
            c.response_cache = sirius_cache::Config::Redis {
                url_env: variable("cache", Form::Url("rediss://:")),
                namespace: "sirius".into(),
                ttl_ms: 1000,
                stale_while_revalidate_ms: 0,
                route_ttl_ms: BTreeMap::new(),
                max_entry_bytes: 1024,
                operation_timeout_ms: 100,
            };
            c.resource_snapshot = Some(ResourceSnapshotConfig {
                cdn_authorization: Default::default(),
                username_env: Some(variable("snapshot user", Form::Plain)),
                catalog_hash_ttl_seconds: 60,
                network: Network {
                    proxy_url_env: c.upstream.proxy_url_env.clone(),
                    proxy_authorization_env: Some(variable("snapshot proxy", Form::Plain)),
                    ..Default::default()
                },
            });
        }
        c
    });
    (configs.into(), credentials)
}

/// Whether the rules accept these regions, as a character of [`SHARED`].
fn answer(configs: &[&Config]) -> char {
    let verdict = || {
        credentials::separate(configs, None)?;
        // The client authorization compares its own secrets when it is built.
        for c in configs {
            if let Some(auth) = c.api_settings()?.client_auth {
                Authenticator::new(&auth.policy, c.region, &auth.protected)?;
            }
        }
        Ok(())
    };
    match verdict() {
        Ok(()) => '+',
        Err(AppError::Config(text)) => {
            let rule = RULES.iter().find(|(_, rule)| *rule == text);
            rule.unwrap_or_else(|| panic!("{text}")).0
        }
        Err(error) => panic!("{error}"),
    }
}
/// Lets every pair share the secret of the first and answers in the form of [`SHARED`].
fn shared(configs: &[&Config], credentials: &[Credential]) -> String {
    let mut table = String::new();
    for (i, own) in credentials.iter().enumerate() {
        let answers = credentials[..i].iter().map(|other| {
            own.set(&other.own_secret());
            answer(configs)
        });
        let row = format!("{:<22}{}", own.name, answers.collect::<String>());
        own.set(&own.own_secret());
        table += row.trim_end();
        table += "\n";
    }
    table
}

#[tokio::test]
async fn only_the_recorded_pairs_of_credentials_may_be_equal() {
    let root = tempfile::tempdir().unwrap();
    let (mut configs, credentials) = every_credential(root.path());
    for c in &configs {
        c.validate().unwrap();
    }
    assert_eq!(answer(&configs.iter().collect::<Vec<_>>()), '+');
    let table = shared(&configs.iter().collect::<Vec<_>>(), &credentials);
    assert_eq!(table, SHARED);
    // The older keys for a single account name the same credential.
    let account = configs[0].accounts.pop().unwrap();
    configs[0].player_id_env = account.player_id_env;
    configs[0].player_credential_env = account.credential_env;
    configs[0].validate().unwrap();
    let table = shared(&configs.iter().collect::<Vec<_>>(), &credentials);
    assert_eq!(table, SHARED);
}

/// Unlike the pairs above, this has no exceptions.
#[tokio::test]
async fn the_metrics_token_is_no_other_credential() {
    let root = tempfile::tempdir().unwrap();
    let (configs, credentials) = every_credential(root.path());
    let configs: Vec<_> = configs.iter().collect();
    let variable = TempEnv::new("SIRIUS_CREDENTIAL_METRICS", "metrics");
    let metrics = metrics::Config {
        token_env: variable.name().into(),
    };
    let separate = || credentials::separate(&configs, Some(&metrics));
    let accepted = separate().unwrap();
    assert_eq!(accepted.metrics.as_deref(), Some("metrics"));
    assert_eq!(accepted.regions.len(), configs.len());
    for other in &credentials {
        variable.set(other.own_secret());
        let refused = separate().err().map(|error| error.to_string());
        let text = "invalid configuration: the metrics token must be distinct from every other credential of the service";
        assert_eq!(refused.as_deref(), Some(text), "{}", other.name);
    }
    // A password in a header counts like a token.
    let git = credentials.iter().find(|c| c.name == "hk git").unwrap();
    std::env::set_var(&git.variable, "Authorization: Basic dXNlcjpwYXNzd29yZA==");
    for (part, accepted) in [
        ("password", false),
        ("user:password", false),
        ("user", true),
    ] {
        variable.set(part);
        assert_eq!(separate().is_ok(), accepted, "{part}");
    }
    let name = variable.name().to_owned();
    drop(variable);
    let missing = format!("invalid configuration: environment variable {name} is not set");
    assert_eq!(separate().err().unwrap().to_string(), missing);
}

/// The tokens reach a component beside the targets that they belong to.
#[tokio::test]
async fn a_component_refuses_another_number_of_tokens_than_of_targets() {
    let root = tempfile::tempdir().unwrap();
    let (configs, _) = every_credential(root.path());
    let c = &configs[0];
    let local = Arc::new(FakeExecutor::new(Err(AppError::NodeUnavailable)));
    for (tokens, accepted) in [(0, false), (1, true), (2, false)] {
        let tokens = vec!["token".to_owned(); tokens];
        let mut routing = c.api_settings().unwrap().routing.unwrap();
        routing.tokens = tokens.clone();
        let queries = QueryService::new(local.clone(), Some(routing));
        assert_eq!(queries.is_ok(), accepted);
        let mut dispatch = c.dispatch_settings().unwrap();
        dispatch.tokens = tokens.clone();
        let worker = sirius_dispatch::worker::Worker::new(dispatch, Box::new(NoSnapshots));
        assert_eq!(worker.is_ok(), accepted);
        let mut notify = c.notify_settings().unwrap();
        notify.tokens = tokens;
        let worker = notify::Worker::new(notify, publication_hub(c));
        assert_eq!(worker.is_ok(), accepted);
    }
}
