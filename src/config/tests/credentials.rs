//! Which credentials may be the same.

use crate::config::{
    credentials,
    fixtures::{
        client_auth_config, master_database_config, master_sync_settings, notification_policy,
        publication_hub, regional_config, routing_target,
    },
    Config, InternalTokenEnvs, Profile,
};
use sirius_client_auth::Authenticator;
use sirius_core::{error::AppError, region::Region};
use sirius_dispatch::fixtures::NoSnapshots;
use sirius_game::{LoginConfig, ResourceSnapshotConfig};
use sirius_http::metrics;
use sirius_master_pipeline::{database_stage, git_stage, notify, update::MasterUpdateConfig};
use sirius_net::download::Network;
use sirius_routing::{fixtures::FakeExecutor, QueryService};
use sirius_testkit::{capture::logged, env::TempEnv};
use std::{collections::BTreeMap, sync::Arc};

/// The pairs that share a secret, one row for each credential and one column for each of those
/// above it. `+` is accepted and `x` refused, as it was when the rules were spread over the program:
/// the places of `x` were recorded then. `w` was accepted without a word and is told by now. The two
/// tokens for one internal route came later: they are refused with everything but the same one of
/// another region.
const SHARED: &str = "\
jp api
jp internal           x
jp peer               xx
jp cdn                wwx
jp game proxy         wwww
jp other node         xx+xw
jp updater            xxxxwx
jp account            wwxwwxw
jp client signing key xxxxxxxx
jp client database    xxxxxxxxx
jp cdn proxy          wwww+wwwxx
jp cdn user           wwwwwwwwxxw
jp master key         wwwwwwwwxxww
jp master iv          wwwwwwwwxxww+
jp consumer           xxxxxxxxwwxxxx
jp database           xxxxxxxxw+xxxxx
jp git                xxxxxxxxwwxxxxxx
jp git proxy          wwww+wwwww+wwwwxw
jp resource read      xxxxxxxxxxxxxxxxxx
jp master notify      xxxxxxxxxxxxxxxxxxx
hk api                +xxwwxxwwwwwwwxxxwxx
hk internal           x+xwwxxwwwwwwwxxxwxxx
hk peer               xxxxwxxxwwwwwwxxxwxxxx
hk cdn                wwx+wxxwwwwwwwxxxwxxwwx
hk game proxy         wwww+wwwww+wwwxxx+xxwwww
hk other node         xxxxwxxxwwwwwwxxxwxxxx+xw
hk updater            xxxxwx+wwwwwwwxxxwxxxxxxwx
hk owner              +xxxwxxxwwwwwwxxxwxx+xxxwxx
hk consumer           xxxxxxxxwwxxxxxxxwxxxxxxxxxx
hk database           xxxxxxxxw+xxxxx+xxxxxxxxxxxxx
hk git                xxxxxxxxwwxxxxxxxwxxxxxxxxxxxx
hk git proxy          wwww+wwwww+wwwwxw+xxwwww+wwwwxw
hk sdk key            wwwwwwwwwwwwwwwwwwxxwwwwwwwwwwww
hk cache              wwwwwwwwwwwwwwwwwwxxwwwwwwwwwwwww
hk snapshot user      wwwwwwwwwww+wwwwwwxxwwwwwwwwwwwwww
hk snapshot proxy     wwww+wwwww+wwwwww+xxwwww+wwwwww+www
hk resource read      xxxxxxxxxxxxxxxxxx+xxxxxxxxxxxxxxxxx
hk master notify      xxxxxxxxxxxxxxxxxxx+xxxxxxxxxxxxxxxxx
";
/// The settings of the credentials below in their region.
const SETTINGS: [(&str, &str); 25] = [
    ("api", "api_token_env"),
    ("internal", "internal_token_env"),
    ("peer", "peer_token_env"),
    ("resource read", "internal_token_envs.resource_read"),
    ("master notify", "internal_token_envs.master_notify"),
    ("cdn", "cdn_credential_env"),
    ("game proxy", "upstream.proxy_authorization_env"),
    ("other node", "node_routing.targets[0].token_env"),
    ("updater", "asset_dispatch.targets[0].token_env"),
    ("account", "accounts[0].credential_env"),
    ("client signing key", "client_auth.signing_key_env"),
    ("client database", "client_auth.database.password_env"),
    ("cdn proxy", "master_update.network.proxy_authorization_env"),
    ("cdn user", "master_update.username_env"),
    ("master key", "master_update.key_hex_env"),
    ("master iv", "master_update.iv_hex_env"),
    ("owner", "master_sync.token_env"),
    ("consumer", "master_notify.targets[0].token_env"),
    ("database", "master_database.connection.password_env"),
    ("git", "master_git.remote.authorization_env"),
    ("git proxy", "master_git.remote.proxy_url_env"),
    ("sdk key", "global_login.sdk_app_key_env"),
    ("cache", "response_cache.url_env"),
    ("snapshot user", "resource_snapshot.username_env"),
    (
        "snapshot proxy",
        "resource_snapshot.network.proxy_authorization_env",
    ),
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
    /// Its path in the document.
    setting: String,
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
            let known = SETTINGS.iter().find(|(known, _)| *known == purpose);
            let credential = Credential {
                name,
                setting: format!("regions.{}.{}", region.name(), known.unwrap().1),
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
        c.internal_token_envs = InternalTokenEnvs {
            resource_read: Some(variable("resource read", Form::Plain)),
            master_notify: Some(variable("master notify", Form::Plain)),
        };
        c
    });
    (configs.into(), credentials)
}

/// The regions as they are in a file of several.
fn profiles(configs: &[Config]) -> Vec<Profile<'_>> {
    let path = |c: &Config| format!("regions.{}", c.region.name());
    let profile = |config| Profile {
        path: path(config),
        config,
    };
    configs.iter().map(profile).collect()
}
/// What the rules say about these regions, as a character of [`SHARED`] with the texts. Those have a
/// line for each pair of credentials that are equal.
async fn answer(configs: &[Config]) -> (char, Vec<String>) {
    let verdict = async { credentials::separate(&profiles(configs), None).map(drop) };
    let (verdict, told) = logged(verdict).await;
    if let Err(problems) = verdict {
        let refused = problems.iter().map(ToString::to_string);
        return ('x', refused.collect());
    }
    // The client authorization compares its own secrets again when it is built.
    for c in configs {
        if let Some(auth) = c.api_settings().unwrap().client_auth {
            Authenticator::new(&auth.policy, c.region, &auth.protected).unwrap();
        }
    }
    (if told.is_empty() { '+' } else { 'w' }, told)
}
/// Lets every pair share the secret of the first and answers in the form of [`SHARED`].
async fn shared(configs: &[Config], credentials: &[Credential]) -> String {
    let mut table = String::new();
    for (i, own) in credentials.iter().enumerate() {
        let mut row = format!("{:<22}", own.name);
        for other in &credentials[..i] {
            own.set(&other.own_secret());
            let (verdict, texts) = answer(configs).await;
            row.push(verdict);
            // One text for the one pair, and with both settings.
            assert_eq!(texts.len(), usize::from(verdict != '+'), "{texts:?}");
            for text in texts {
                let both = [&own.setting, &other.setting];
                assert!(both.iter().all(|s| text.contains(*s)), "{text}");
                assert!(!text.contains(&other.own_secret()), "{text}");
            }
        }
        own.set(&own.own_secret());
        table += row.trim_end();
        table += "\n";
    }
    table
}

#[tokio::test]
async fn only_the_recorded_pairs_of_credentials_may_be_equal() {
    let root = tempfile::tempdir().unwrap();
    let (mut configs, mut credentials) = every_credential(root.path());
    for c in &configs {
        c.validate().unwrap();
    }
    assert_eq!(answer(&configs).await, ('+', Vec::new()));
    assert_eq!(shared(&configs, &credentials).await, SHARED);
    // The older keys for a single account name the same credential.
    let account = configs[0].accounts.pop().unwrap();
    configs[0].player_id_env = account.player_id_env;
    configs[0].player_credential_env = account.credential_env;
    configs[0].validate().unwrap();
    let known = credentials.iter_mut().find(|c| c.name == "jp account");
    known.unwrap().setting = "regions.jp.player_credential_env".into();
    assert_eq!(shared(&configs, &credentials).await, SHARED);
}

/// A password may be any text. Only what is sent as a token to or by another service, and a key, has a
/// rule of its own.
#[tokio::test]
async fn a_credential_may_have_letters_outside_of_ascii() {
    const ASCII: [&str; 9] = [
        "other node",
        "updater",
        "owner",
        "consumer",
        "resource read",
        "master notify",
        "master key",
        "master iv",
        "git",
    ];
    let root = tempfile::tempdir().unwrap();
    let (configs, credentials) = every_credential(root.path());
    for credential in &credentials {
        credential.set(&format!("{}\u{fc}", credential.own_secret()));
        let (verdict, texts) = answer(&configs).await;
        let (_, purpose) = credential.name.split_once(' ').unwrap();
        let expected = if ASCII.contains(&purpose) { 'x' } else { '+' };
        assert_eq!(verdict, expected, "{}: {texts:?}", credential.name);
        credential.set(&credential.own_secret());
    }
}

/// The text alone already tells it, before anything is read.
#[test]
fn a_token_for_one_route_has_a_variable_of_its_own() {
    let refused = |own: &str, read: &str, notify: &str| {
        let mut c = regional_config(Region::Jp);
        c.internal_token_env = "FULL".into();
        c.peer_token_env = Some("PEER".into());
        c.internal_token_envs = InternalTokenEnvs {
            resource_read: Some(read.into()),
            master_notify: Some(notify.into()),
        };
        if own == "api" {
            c.api_token_env = read.into();
        }
        c.validate().err().map(|error| error.to_string())
    };
    let own = "must name a variable of its own";
    let read = format!("internal_token_envs.resource_read: {own}");
    let notify = format!("internal_token_envs.master_notify: {own}");
    let peer = format!("peer_token_env: {own}");
    let empty = "internal_token_envs.resource_read: must not be empty".to_owned();
    for (values, expected) in [
        (("", "READ", "NOTIFY"), None),
        (("", "FULL", "NOTIFY"), Some(read.clone())),
        (("api", "READ", "NOTIFY"), Some(read)),
        (("", "READ", "READ"), Some(notify)),
        (("", "PEER", "NOTIFY"), Some(peer)),
        (("", "", "NOTIFY"), Some(empty)),
    ] {
        assert_eq!(
            refused(values.0, values.1, values.2),
            expected,
            "{values:?}"
        );
    }
}

/// Unlike the pairs above, this has no exceptions.
#[tokio::test]
async fn the_metrics_token_is_no_other_credential() {
    let root = tempfile::tempdir().unwrap();
    let (configs, credentials) = every_credential(root.path());
    let variable = TempEnv::new("SIRIUS_CREDENTIAL_METRICS", "metrics");
    let metrics = metrics::Config {
        token_env: variable.name().into(),
    };
    let separate = || credentials::separate(&profiles(&configs), Some(&metrics));
    let accepted = separate().unwrap();
    assert_eq!(accepted.metrics.as_deref(), Some("metrics"));
    assert_eq!(accepted.regions.len(), configs.len());
    for other in &credentials {
        variable.set(other.own_secret());
        let refused = separate().err().map(|error| error.to_string());
        let same = &other.setting;
        let text = format!("metrics.token_env: must not hold the same credential as {same}");
        assert_eq!(refused, Some(text));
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
    let missing = format!("metrics.token_env: environment variable {name} is not set");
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
