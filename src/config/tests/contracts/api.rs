//! The API configuration: `config/api.yaml` names every key, `config/defaults.json` says what a
//! missing one means.

use super::{
    keys::{assert_every_key_is_named, assert_read, defaults, documents, never_changed, Document},
    sections::{self as sections, fields},
};
use crate::config::{Config, DeploymentConfig, MultiConfig};
use serde_json::{json, Value};
use sirius_master_pipeline::{database_stage, git_stage, update::MasterUpdateConfig};
use sirius_net::download::Network;
use sirius_testkit::contracts::assert_recorded;
use std::{collections::BTreeMap, path::Path};

fn list<T>(items: &[T], write: impl Fn(&T) -> Value) -> Value {
    items.iter().map(write).collect()
}

fn deployment(c: &MultiConfig) -> Value {
    fields!(c, MultiConfig {
        logging = logging.as_ref().map(sections::logging),
        listen,
        internal_listen,
        tls = tls.as_ref().map(sections::tls),
        access_log = access_log.as_ref().map(sections::access_log),
        http_compression = http_compression
            .as_ref()
            .map(sections::http_compression),
        metrics = metrics.as_ref().map(sections::metrics),
        region_health = region_health.as_ref().map(sections::region_health),
        regions = regions
            .iter()
            .map(|(name, region)| (name, profile(region)))
            .collect::<BTreeMap<_, _>>(),
    })
}
fn profile(c: &Config) -> Value {
    fields!(c, Config {
        master_database = master_database.as_ref().map(|c| {
            fields!(c, database_stage::Config {
                connection = sections::database(connection),
                interval_seconds,
            })
        }),
        master_git = master_git.as_ref().map(git),
        master_notify = master_notify.as_ref().map(sections::master_notify),
        master_sync = master_sync.as_ref().map(sections::master_sync),
        node_routing = node_routing.as_ref().map(routing),
        peer_token_env,
        asset_dispatch = asset_dispatch.as_ref().map(dispatch),
        client_auth = client_auth.as_ref().map(clients),
        logging = logging.as_ref().map(sections::logging),
        region,
        platform,
        // Absent is not the same as the default, which is that of another region.
        protocol_directory = protocol_directory
            .as_deref()
            .unwrap_or(Path::new(sirius_game::DEFAULT_PROTOCOL_DIRECTORY)),
        listen,
        internal_listen,
        tls = tls.as_ref().map(sections::tls),
        access_log = access_log.as_ref().map(sections::access_log),
        http_compression = http_compression
            .as_ref()
            .map(sections::http_compression),
        metrics = metrics.as_ref().map(sections::metrics),
        region_health = region_health.as_ref().map(sections::region_health),
        environment,
        endpoint,
        client_version,
        session_lock,
        upstream = upstream_policy(upstream),
        response_cache = cache(response_cache),
        api_token_env,
        internal_token_env,
        internal_token_envs = fields!(internal_token_envs, crate::config::InternalTokenEnvs {
            resource_read, master_notify,
        }),
        accounts = list(accounts, |account| {
            fields!(account, sirius_game::AccountConfig {
                name, player_id_env, credential_env, credentials_file, global_identity_file,
            })
        }),
        account_pool = fields!(account_pool, sirius_game::PoolPolicy {
            failure_threshold, cooldown_seconds,
        }),
        global_login = global_login.as_ref().map(login),
        player_id_env,
        player_credential_env,
        master_directory,
        master_update = master_update.as_ref().map(update),
        master_retention = master_retention.as_ref().map(sections::retention),
        resource_snapshot = resource_snapshot.as_ref().map(|c| {
            fields!(c, sirius_game::ResourceSnapshotConfig {
                cdn_authorization = authorization(cdn_authorization),
                username_env,
                catalog_hash_ttl_seconds,
                network = cdn_network(network),
            })
        }),
        default_cdn_root,
        cdn_credential_env,
    })
}
fn upstream_policy(c: &sirius_game::UpstreamConfig) -> Value {
    fields!(
        c,
        sirius_game::UpstreamConfig {
            connect_timeout_ms,
            proxy_url_env,
            proxy_authorization_env,
            timeout_ms,
            max_response_bytes,
            max_inflight,
            anonymous_attempts,
            retry_delay_ms,
            anonymous_max_inflight,
            coalesce_public_reads,
            http2_keepalive_interval_ms,
            http2_keepalive_timeout_ms,
            version_max_age_seconds,
        }
    )
}
fn cache(c: &sirius_cache::Config) -> Value {
    use sirius_cache::{Config, Route};
    let routes = |ttl: &BTreeMap<Route, u64>| {
        ttl.iter()
            .map(|(route, ttl)| {
                let name = match route {
                    Route::Announcements => "announcements",
                    Route::Announcement => "announcement",
                    Route::EventRankings => "event_rankings",
                    Route::SongRankings => "song_rankings",
                    Route::ChallengeRankings => "challenge_rankings",
                };
                (name.to_owned(), Value::from(*ttl))
            })
            .collect::<Value>()
    };
    match c {
        Config::Disabled => json!({"backend": "disabled"}),
        Config::Memory {
            ttl_ms,
            stale_while_revalidate_ms,
            route_ttl_ms,
            max_entries,
            max_bytes,
            max_entry_bytes,
        } => json!({
            "backend": "memory",
            "ttl_ms": ttl_ms,
            "stale_while_revalidate_ms": stale_while_revalidate_ms,
            "route_ttl_ms": routes(route_ttl_ms),
            "max_entries": max_entries,
            "max_bytes": max_bytes,
            "max_entry_bytes": max_entry_bytes,
        }),
        Config::Redis {
            url_env,
            namespace,
            ttl_ms,
            stale_while_revalidate_ms,
            route_ttl_ms,
            max_entry_bytes,
            operation_timeout_ms,
        } => json!({
            "backend": "redis",
            "url_env": url_env,
            "namespace": namespace,
            "ttl_ms": ttl_ms,
            "stale_while_revalidate_ms": stale_while_revalidate_ms,
            "route_ttl_ms": routes(route_ttl_ms),
            "max_entry_bytes": max_entry_bytes,
            "operation_timeout_ms": operation_timeout_ms,
        }),
    }
}
fn clients(c: &sirius_client_auth::Config) -> Value {
    fields!(c, sirius_client_auth::Config {
        signing_key_env,
        cache_seconds,
        cache_entries,
        database = fields!(database, sirius_client_auth::Database {
            host, port, database, username, password_env, root_certificate, plaintext_loopback,
            timeout_seconds, max_connections,
        }),
    })
}
fn login(c: &sirius_game::LoginConfig) -> Value {
    fields!(
        c,
        sirius_game::LoginConfig {
            sdk_origin,
            sdk_app_key_env,
            sdk_timeout_ms,
            login_min_interval_seconds,
            max_logins_per_day,
            aegis_cooldown_seconds,
            concurrent_device_limit,
            state_directory,
            sdk_refusal_retry_seconds,
            sdk_keepalive_seconds,
        }
    )
}
fn routing(c: &sirius_routing::Config) -> Value {
    fields!(c, sirius_routing::Config {
        local_priority,
        targets = list(targets, |target| {
            fields!(target, sirius_routing::TargetConfig {
                name, origin, token_env, priority, regional_paths, allow_http,
            })
        }),
        timeout_ms,
        max_inflight,
        failure_threshold,
        cooldown_ms,
        transport = fields!(transport, sirius_internal::peer::client::Policy {
            connect_timeout_ms, request_timeout_ms, max_response_bytes,
        }),
    })
}
fn dispatch(c: &sirius_dispatch::config::Config) -> Value {
    fields!(c, sirius_dispatch::config::Config {
        state_directory,
        interval_seconds,
        request_timeout_ms,
        history_capacity,
        targets = list(targets, |target| {
            fields!(target, sirius_dispatch::config::Target {
                origin, token_env, user_agent, allow_http, profile, profile_revision,
                require_full_catalog, require_full_export, require_publication,
            })
        }),
    })
}
fn authorization(c: &sirius_net::authorization::CdnAuthorization) -> &'static str {
    match c {
        sirius_net::authorization::CdnAuthorization::Basic => "basic",
        sirius_net::authorization::CdnAuthorization::None => "none",
    }
}
fn cdn_network(c: &Network) -> Value {
    fields!(
        c,
        Network {
            connect_timeout_ms,
            request_timeout_ms,
            update_timeout_seconds,
            attempts,
            retry_delay_ms,
            max_retry_delay_ms,
            proxy_url_env,
            proxy_authorization_env,
        }
    )
}
fn update(c: &MasterUpdateConfig) -> Value {
    fields!(c, MasterUpdateConfig {
        network = cdn_network(network),
        cdn_authorization = authorization(cdn_authorization),
        username_env,
        key_hex_env,
        iv_hex_env,
        interval_seconds,
    })
}
fn git(c: &git_stage::Config) -> Value {
    use sirius_master_git::{CommitPolicy, Identity, Layout, Remote, Signing, SigningFormat};
    let identity = |c: &Identity| fields!(c, Identity { name, email });
    fields!(c, git_stage::Config {
        commit = fields!(commit, CommitPolicy {
            author = identity(author),
            committer = committer.as_ref().map(identity),
            signing = signing.as_ref().map(|c| fields!(c, Signing {
                format = match format {
                    SigningFormat::Openpgp => "openpgp",
                    SigningFormat::Ssh => "ssh",
                },
                key,
                program,
            })),
        }),
        state_directory,
        interval_seconds,
        remote = remote.as_ref().map(|c| fields!(c, Remote {
            url, authorization_env, proxy_url_env, allow_http, allow_file,
        })),
        layout = match layout {
            Layout::Native => "native",
            Layout::IndentedRoot => "indented_root",
        },
        branch,
        timeout_seconds,
    })
}

fn read_deployment(value: Value) -> Result<Value, String> {
    serde_json::from_value(value)
        .map(|c| deployment(&c))
        .map_err(|e| e.to_string())
}
fn read_profile(value: Value) -> Result<Value, String> {
    serde_json::from_value(value)
        .map(|c| profile(&c))
        .map_err(|e| e.to_string())
}
/// The deployment of several regions and the single region of `api.yaml`.
fn api_documents() -> Vec<Document> {
    let texts = documents("config/api.yaml");
    assert_eq!(texts.len(), 2);
    let value = |text: &str| yaml_serde::from_str(text).unwrap();
    vec![
        Document {
            section: "deployment",
            value: value(&texts[0]),
            read: read_deployment,
        },
        Document {
            section: "profile",
            value: value(&texts[1]),
            read: read_profile,
        },
    ]
}

#[test]
fn api_yaml_names_every_key() {
    // A disabled cache ignores the settings of the other backends instead of refusing them.
    assert_eq!(
        Vec::from_iter(assert_every_key_is_named(&api_documents())),
        [r#"response_cache Some("disabled")"#]
    );
    // The loopback exception excludes the root certificate.
    assert_eq!(
        never_changed(&api_documents()),
        ["client_auth.database.plaintext_loopback"]
    );
}
#[test]
fn api_yaml_is_read_into_its_fields() {
    let texts = documents("config/api.yaml");
    let mut several: MultiConfig = yaml_serde::from_str(&texts[0]).unwrap();
    let single: Config = yaml_serde::from_str(&texts[1]).unwrap();
    let written = api_documents();
    assert_read(&written[0].value, &deployment(&several), "");
    assert_read(&written[1].value, &profile(&single), "");
    if cfg!(windows) {
        // The path of the signing program is absolute on Unix only.
        let git = several.regions.get_mut("jp").unwrap().master_git.as_mut();
        git.unwrap().commit.signing.as_mut().unwrap().program = None;
    }
    // The text is enough for that: none of the variables that it names is set.
    let several = DeploymentConfig::Multi(Box::new(several));
    several.validate().unwrap();
    let single = DeploymentConfig::Single(Box::new(single));
    single.validate().unwrap();
    // What only Git reads is looked at early, too, but as a step of its own.
    single.check_environment().unwrap();
    assert!(several.check_environment().is_err());
    std::env::set_var("CONTRACT_GIT_PROXY", "http://proxy.example.invalid:8080");
    std::env::set_var(
        "CONTRACT_GIT_AUTHORIZATION",
        "Authorization: Bearer contract",
    );
    several.check_environment().unwrap();
}
#[test]
fn api_defaults_are_recorded() {
    let defaults = defaults(&api_documents());
    assert_eq!(Vec::from_iter(defaults.keys()), [&"deployment", &"profile"]);
    for (section, keys) in defaults {
        assert_recorded("config/defaults.json", section, &keys.into());
    }
}
