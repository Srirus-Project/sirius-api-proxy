//! Which credentials may be the same.

#[cfg(unix)]
use crate::config::DeploymentConfig;
use crate::{
    client_auth::Authenticator,
    config::{credentials, Config},
    error::AppError,
    game_settings::ResourceSnapshotConfig,
    global_account::LoginConfig,
    master_update::MasterUpdateConfig,
    node_routing::QueryService,
    region::Region,
    response_cache,
    tests::support::{
        client_auth_config, master_database_config, master_sync_settings, notification_policy,
        prepare_registry, publication_hub, regional_config, registry_fixture,
        registry_owner_config, routing_target, NoSnapshots,
    },
};
use sirius_net::download::Network;
use sirius_routing::fixtures::FakeExecutor;
use sirius_testkit::env::TempEnv;
use std::{collections::BTreeMap, sync::Arc};

#[cfg(unix)]
#[test]
fn master_git_worker_rejects_credential_scope_reuse_and_invalid_configuration() {
    use base64::Engine;
    let (root, _, source, _) = registry_fixture();
    let mut cfg = regional_config(Region::Jp);
    let name = format!("SIRIUS_GIT_WORKER_{}", uuid::Uuid::new_v4().simple());
    cfg.master_directory = Some(source);
    cfg.master_git = Some(crate::master_git_worker::Config {
        layout: Default::default(),
        branch: sirius_master_git::DEFAULT_BRANCH.into(),
        commit: Default::default(),
        state_directory: root.path().join("git"),
        interval_seconds: 10,
        timeout_seconds: 120,
        remote: Some(sirius_master_git::Remote {
            proxy_url_env: None,
            url: "https://git.example/repo.git".into(),
            authorization_env: Some(name.clone()),
            allow_file: false,
            allow_http: false,
        }),
    });
    for value in [
        "Authorization: Bearer public-jp".to_owned(),
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:internal-jp")
        ),
        "Authorization: Basic malformed".to_owned(),
    ] {
        std::env::set_var(&name, value);
        assert!(credentials::git(&[&cfg]).is_err());
    }
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    assert!(credentials::git(&[&cfg]).is_ok());
    assert!(cfg.validate().is_ok());
    let mut other = regional_config(Region::En);
    let other_name = format!("SIRIUS_GIT_OTHER_{}", uuid::Uuid::new_v4().simple());
    other.master_git = cfg.master_git.clone();
    other
        .master_git
        .as_mut()
        .unwrap()
        .remote
        .as_mut()
        .unwrap()
        .authorization_env = Some(other_name.clone());
    std::env::set_var(
        &other_name,
        format!(
            "Authorization: Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:independent-git-fixture")
        ),
    );
    assert!(credentials::git(&[&cfg, &other]).is_err());
    other.master_git = None;
    std::env::set_var(&name, "Authorization: Bearer internal-en");
    assert!(credentials::git(&[&cfg, &other]).is_err());
    std::env::set_var(&name, "Authorization: Bearer independent-git-fixture");
    std::env::remove_var(other_name);
    cfg.master_git.as_mut().unwrap().interval_seconds = 86401;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 9;
    assert!(cfg.validate().is_err());
    cfg.master_git.as_mut().unwrap().interval_seconds = 10;
    let hub = publication_hub(&cfg);
    for (timeout, valid) in [(9, false), (10, true), (600, true), (601, false)] {
        cfg.master_git.as_mut().unwrap().timeout_seconds = timeout;
        assert_eq!(cfg.validate().is_ok(), valid, "{timeout}");
        let deployment = DeploymentConfig::Single(Box::new(cfg.clone()));
        assert_eq!(deployment.prepare().is_ok(), valid, "{timeout}");
        assert_eq!(
            crate::master_git_worker::Worker::new(cfg.git_settings().unwrap(), hub.clone()).is_ok(),
            valid,
            "{timeout}"
        );
    }
    cfg.master_git.as_mut().unwrap().timeout_seconds = 120;
    cfg.master_directory = None;
    assert!(cfg.validate().is_err());
    std::env::remove_var(name);
}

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
        c.node_routing = Some(crate::node_routing::Config {
            targets: vec![target],
            ..Default::default()
        });
        c.asset_dispatch = Some(crate::asset_dispatch::Config {
            state_directory: root.join(region.name()).join("outbox"),
            interval_seconds: 10,
            request_timeout_ms: 1000,
            history_capacity: 100,
            targets: vec![crate::asset_dispatch::Target {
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
            c.accounts.push(crate::accounts::AccountConfig {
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
        c.master_database = Some(crate::master_database_worker::Config {
            connection,
            interval_seconds: 60,
        });
        c.master_git = Some(crate::master_git_worker::Config {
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
            c.response_cache = response_cache::Config::Redis {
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
        credentials::separate(configs)?;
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

#[tokio::test]
async fn a_registry_shares_a_credential_only_between_its_consumers() {
    let root = tempfile::tempdir().unwrap();
    let mut cfg = registry_owner_config("http://127.0.0.1:9".into(), root.path().into());
    let mut connection = master_database_config();
    connection.password_env = TempEnv::new("SIRIUS_REGISTRY_DATABASE", "").keep();
    let mut consumers = notification_policy("http://127.0.0.1:9".into());
    let mut second = notification_policy("http://127.0.0.1:10".into()).targets;
    second[0].name = "second".into();
    consumers.targets.append(&mut second);
    let owner = cfg.owner.as_mut().unwrap();
    owner.staging_directory = Some(root.path().join("staging"));
    let variables = [
        cfg.token_env.clone(),
        owner.internal_token_env.clone(),
        owner.source.as_ref().unwrap().token_env.clone(),
        connection.password_env.clone(),
        consumers.targets[0].token_env.clone(),
        consumers.targets[1].token_env.clone(),
    ];
    cfg.backend = crate::registry_service::Backend::Postgres { connection };
    cfg.notify = Some(consumers);
    for (i, name) in variables.iter().enumerate() {
        std::env::set_var(name, format!("secret-{i}"));
    }
    prepare_registry(&cfg).map(|_| ()).unwrap();
    for (i, own) in variables.iter().enumerate() {
        for other in 0..i {
            std::env::set_var(own, format!("secret-{other}"));
            let accepted = match prepare_registry(&cfg) {
                Ok(_) => true,
                Err(AppError::Config("invalid standalone registry configuration")) => false,
                Err(error) => panic!("{error}"),
            };
            assert_eq!(accepted, (other, i) == (4, 5), "{other} {i}");
        }
        std::env::set_var(own, format!("secret-{i}"));
    }
}

/// The database of the test above is not what makes the difference.
#[tokio::test]
async fn a_registry_of_files_keeps_the_token_of_its_owner_apart() {
    let root = tempfile::tempdir().unwrap();
    let cfg = registry_owner_config("http://127.0.0.1:9".into(), root.path().into());
    assert!(prepare_registry(&cfg).is_ok());
    let admin = &cfg.owner.as_ref().unwrap().internal_token_env;
    std::env::set_var(admin, "registry-read");
    assert!(prepare_registry(&cfg).is_err());
}

#[test]
fn registry_notification_credentials_are_separate_and_policy_is_bounded() {
    let (_root, _input, source, _) = registry_fixture();
    let mut cfg = registry_owner_config("https://owner.example.invalid".into(), source);
    cfg.owner.as_mut().unwrap().source = None;
    cfg.notify = Some(notification_policy(
        "https://consumer.example.invalid".into(),
    ));
    assert!(prepare_registry(&cfg).unwrap().notifier.is_some());
    let target_env = cfg.notify.as_ref().unwrap().targets[0].token_env.clone();
    for reused in ["registry-read", "registry-admin"] {
        std::env::set_var(&target_env, reused);
        assert!(prepare_registry(&cfg).is_err(), "{reused} must be rejected");
    }
    let mut with_source = registry_owner_config(
        "https://owner.example.invalid".into(),
        std::path::PathBuf::from("unused"),
    );
    with_source.notify = cfg.notify.clone();
    std::env::set_var(&target_env, "owner-read");
    assert!(prepare_registry(&with_source).is_err());
    std::env::set_var(&target_env, "consumer-admin");
    for change in [
        |p: &mut crate::master_notify::Config| p.interval_seconds = 9,
        |p: &mut crate::master_notify::Config| p.request_timeout_ms = 30_001,
        |p: &mut crate::master_notify::Config| p.targets.clear(),
        |p: &mut crate::master_notify::Config| {
            p.targets[0].origin = "ftp://consumer.example.invalid".into()
        },
        |p: &mut crate::master_notify::Config| {
            let copy = p.targets[0].clone();
            p.targets.push(copy)
        },
    ] {
        let mut bad = cfg.clone();
        change(bad.notify.as_mut().unwrap());
        assert!(prepare_registry(&bad).is_err());
    }
    let parsed: Result<crate::registry_service::Config, _> = yaml_serde::from_str(
        "listen: 127.0.0.1:0\ntoken_env: X\nscope: {region: jp, environment: production, platform: Android}\nbackend: {kind: files, directory: m}\nnotify: {targets: [], unknown: 1}\n",
    );
    assert!(parsed.is_err());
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
        let worker = crate::asset_dispatch::Worker::new(dispatch, Box::new(NoSnapshots));
        assert_eq!(worker.is_ok(), accepted);
        let mut notify = c.notify_settings().unwrap();
        notify.tokens = tokens;
        let worker = crate::master_notify::Worker::new(notify, publication_hub(c));
        assert_eq!(worker.is_ok(), accepted);
    }
}
