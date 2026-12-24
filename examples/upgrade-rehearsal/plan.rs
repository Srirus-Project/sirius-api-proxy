//! The deployment: a publisher for JP and HK, a registry that pulls from it, and a consumer that pulls
//! from the registry and sends its public queries to the publisher. Every kind of stored state has a
//! place in it. The files use no key that 1.3.7 does not know.
use crate::outside::{self, Outside};
use serde_json::{json, Value};
use sirius_testkit::sdk::{identity_file, APP_KEY};
use std::{collections::BTreeMap, net::TcpListener, path::Path};

pub const ENVIRONMENT: &str = "rehearsal";
pub const JP_API: &str = "jp-api-token";
pub const JP_INTERNAL: &str = "jp-internal-token";
pub const HK_API: &str = "hk-api-token";
pub const HK_INTERNAL: &str = "hk-internal-token";
pub const REGISTRY: &str = "registry-token";
pub const REGISTRY_INTERNAL: &str = "registry-internal-token";
pub const CONSUMER_API: &str = "consumer-api-token";
pub const CONSUMER_INTERNAL: &str = "consumer-internal-token";
pub const METRICS: &str = "metrics-token";
/// The issuer of client tokens has it, too.
pub const CLIENT_KEY: &str = "rehearsal-client-signing-key-0123456789";
/// The bare repositories that take the place of a Git server.
pub const JP_REMOTE: &str = "git/jp.git";
pub const HK_REMOTE: &str = "git/hk.git";
/// How many snapshots the publisher keeps for JP.
pub const KEPT: usize = 3;
/// The seconds between two passes of the workers. These are the shortest that 1.3.7 accepts.
const PULL: u64 = 60;
const PUSH: u64 = 10;

/// The PostgreSQL server that `scripts/upgrade-rehearsal.sh` has prepared.
pub struct Postgres {
    pub port: u16,
}
impl Postgres {
    /// Each user of the server has a database of its own name, and `{name}-password` as its password.
    fn connection(&self, name: &str) -> Value {
        json!({
            "host": "127.0.0.1",
            "port": self.port,
            "database": name,
            "username": name,
            "password_env": password_variable(name),
            "plaintext_loopback": true,
            "timeout_seconds": 30,
        })
    }
}
const DATABASES: [&str; 3] = ["mirror", "registry", "clients"];
fn password_variable(name: &str) -> String {
    format!("REHEARSAL_{}_PASSWORD", name.to_uppercase())
}

/// The files of the three services.
pub struct Plan {
    pub publisher: Value,
    pub registry: Value,
    pub consumer: Value,
    /// An address for the internal routes. Only the last steps use it.
    pub second: String,
    /// Every variable that a file names. The services share them.
    pub environment: BTreeMap<String, String>,
}

/// `N` addresses that nobody uses. They stay the same through all steps, as they do in a deployment,
/// so they are below the ports that the system gives to outgoing connections.
fn addresses<const N: usize>() -> [String; N] {
    let mut free = (20_000..30_000)
        .map(|port| format!("127.0.0.1:{port}"))
        .filter(|address| TcpListener::bind(address).is_ok());
    std::array::from_fn(|_| free.next().expect("a free port"))
}

fn local(address: &str) -> String {
    format!("http://{address}")
}

pub fn plan(root: &Path, outside: &Outside, postgres: &Postgres, sdk_port: u16) -> Plan {
    let [publisher, registry, consumer, second] = addresses();
    let certificate = root.join("certificate.pem");
    std::fs::write(&certificate, sirius_testkit::tls::LISTENER_CERT).unwrap();
    let identity = identity_file(root, json!({}));

    let mut environment: BTreeMap<_, _> = [
        ("JP_API", JP_API),
        ("JP_INTERNAL", JP_INTERNAL),
        ("JP_PEER", "jp-peer-token"),
        ("HK_API", HK_API),
        ("HK_INTERNAL", HK_INTERNAL),
        ("REGISTRY", REGISTRY),
        ("REGISTRY_INTERNAL", REGISTRY_INTERNAL),
        ("CONSUMER_API", CONSUMER_API),
        ("CONSUMER_INTERNAL", CONSUMER_INTERNAL),
        ("UPDATER", "updater-token"),
        ("PLAYER", outside::PLAYER),
        ("PLAYER_CREDENTIAL", "rehearsal-player-credential"),
        ("CDN_USERNAME", outside::CDN_USERNAME),
        ("CDN_PASSWORD", outside::CDN_PASSWORD),
        ("SDK_KEY", APP_KEY),
        ("CLIENT_KEY", CLIENT_KEY),
        ("REDIS_URL", outside.redis_url()),
        // Only for the last steps, which use the new settings.
        ("METRICS", METRICS),
        ("RESOURCE_READ", "resource-read-token"),
        ("MASTER_NOTIFY", "master-notify-token"),
    ]
    .map(|(name, value)| (format!("REHEARSAL_{name}"), value.to_owned()))
    .into();
    // The key and the IV of the synthetic Master files.
    let hex = |first: u8| {
        (first..first + 32)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    environment.insert("REHEARSAL_MASTER_KEY".into(), hex(0));
    environment.insert("REHEARSAL_MASTER_IV".into(), hex(32));
    for name in DATABASES {
        environment.insert(password_variable(name), format!("{name}-password"));
    }
    // What every client but that of the game trusts.
    environment.insert(
        "SSL_CERT_FILE".into(),
        certificate.to_str().unwrap().to_owned(),
    );

    let update = |authorization: &str| {
        json!({
            "cdn_authorization": authorization,
            "key_hex_env": "REHEARSAL_MASTER_KEY",
            "iv_hex_env": "REHEARSAL_MASTER_IV",
            "interval_seconds": PULL,
        })
    };
    let git = |state: &str, layout: &str, remote: &str| {
        let remote = root.join(remote);
        json!({
            "state_directory": state,
            "interval_seconds": PUSH,
            "layout": layout,
            "branch": "main",
            "remote": {"url": format!("file://{}", remote.display()), "allow_file": true},
        })
    };
    let mut jp_update = update("basic");
    jp_update["username_env"] = "REHEARSAL_CDN_USERNAME".into();
    let jp_root = outside.cdn_root("jp");
    let jp = json!({
        "region": "jp",
        "environment": ENVIRONMENT,
        "endpoint": outside.jp_endpoint(),
        "client_version": "1.0.5",
        "api_token_env": "REHEARSAL_JP_API",
        "internal_token_env": "REHEARSAL_JP_INTERNAL",
        "peer_token_env": "REHEARSAL_JP_PEER",
        "accounts": [{
            "name": "service",
            "player_id_env": "REHEARSAL_PLAYER",
            "credential_env": "REHEARSAL_PLAYER_CREDENTIAL",
        }],
        "client_auth": {
            "signing_key_env": "REHEARSAL_CLIENT_KEY",
            "database": postgres.connection("clients"),
        },
        "default_cdn_root": jp_root,
        "cdn_credential_env": {jp_root.as_str(): "REHEARSAL_CDN_PASSWORD"},
        "master_directory": "data/jp/master",
        "master_update": jp_update,
        "master_retention": {"keep_snapshots": KEPT},
        "master_git": git("data/jp/git", "native", JP_REMOTE),
        "master_database": {
            "interval_seconds": PUSH,
            "connection": postgres.connection("mirror"),
        },
        "master_notify": {
            "interval_seconds": PUSH,
            "targets": [{
                "name": "registry",
                "origin": local(&registry),
                "token_env": "REHEARSAL_REGISTRY_INTERNAL",
                "allow_http": true,
            }],
        },
        "asset_dispatch": {
            "state_directory": "data/jp/dispatch",
            "interval_seconds": PUSH,
            "request_timeout_ms": 5000,
            "history_capacity": 100,
            "targets": [{
                "origin": outside.updater,
                "token_env": "REHEARSAL_UPDATER",
                "allow_http": true,
                "profile": "full",
                "profile_revision": "1",
                "require_full_catalog": true,
                "require_full_export": true,
                "require_publication": false,
            }],
        },
    });
    let hk = json!({
        "region": "hk",
        "environment": ENVIRONMENT,
        "endpoint": outside.hk_endpoint(),
        "client_version": "1.0.3",
        "api_token_env": "REHEARSAL_HK_API",
        "internal_token_env": "REHEARSAL_HK_INTERNAL",
        "accounts": [{"name": "guest", "global_identity_file": identity}],
        "global_login": {
            "sdk_origin": format!("https://localhost:{sdk_port}"),
            "sdk_app_key_env": "REHEARSAL_SDK_KEY",
            "state_directory": "data/sdk",
        },
        "response_cache": {
            "backend": "redis",
            "url_env": "REHEARSAL_REDIS_URL",
            "namespace": "rehearsal",
            "ttl_ms": 300_000,
            "max_entry_bytes": 65_536,
            "operation_timeout_ms": 2000,
        },
        "default_cdn_root": outside.cdn_root("hk"),
        "cdn_credential_env": {},
        "resource_snapshot": {"cdn_authorization": "none"},
        "master_directory": "data/hk/master",
        "master_update": update("none"),
        "master_git": git("data/hk/git", "indented_root", HK_REMOTE),
    });
    let logging = json!({"format": "json"});
    Plan {
        publisher: json!({
            "listen": publisher,
            "logging": logging,
            "regions": {"jp": jp, "hk": hk},
        }),
        registry: json!({
            "listen": registry,
            "logging": logging,
            "token_env": "REHEARSAL_REGISTRY",
            "scope": {"region": "jp", "environment": ENVIRONMENT, "platform": "iOS"},
            "backend": {"kind": "postgres", "connection": postgres.connection("registry")},
            "owner": {
                "internal_token_env": "REHEARSAL_REGISTRY_INTERNAL",
                "staging_directory": "data/master",
                "source": {
                    "origin": local(&publisher),
                    "token_env": "REHEARSAL_JP_API",
                    "regional_paths": true,
                    "allow_http": true,
                    "interval_seconds": PULL,
                },
            },
            "notify": {
                "interval_seconds": PUSH,
                "targets": [{
                    "name": "consumer",
                    "origin": local(&consumer),
                    "token_env": "REHEARSAL_CONSUMER_INTERNAL",
                    "allow_http": true,
                }],
            },
        }),
        consumer: json!({
            "listen": consumer,
            "logging": logging,
            "region": "jp",
            "environment": ENVIRONMENT,
            "endpoint": outside.jp_endpoint(),
            "client_version": "1.0.5",
            "api_token_env": "REHEARSAL_CONSUMER_API",
            "internal_token_env": "REHEARSAL_CONSUMER_INTERNAL",
            "default_cdn_root": jp_root,
            "cdn_credential_env": {jp_root.as_str(): "REHEARSAL_CDN_PASSWORD"},
            "master_directory": "data/master",
            "master_sync": {
                "origin": local(&registry),
                "token_env": "REHEARSAL_REGISTRY",
                "allow_http": true,
                "interval_seconds": PULL,
            },
            "node_routing": {
                "local_priority": null,
                "targets": [{
                    "name": "publisher",
                    "origin": local(&publisher),
                    "token_env": "REHEARSAL_JP_PEER",
                    "priority": 10,
                    "regional_paths": true,
                    "allow_http": true,
                }],
            },
        }),
        second,
        environment,
    }
}

/// The settings that are new after 1.3.7, each as the change that it makes to a file.
pub fn new_settings(second: &str, registry: bool) -> Vec<(&'static str, Value)> {
    let owner = "REHEARSAL_MASTER_NOTIFY";
    let tokens = match registry {
        true => json!({"owner": {"internal_token_envs": {"master_notify": owner}}}),
        false => json!({"regions": {"jp": {"internal_token_envs": {
            "resource_read": "REHEARSAL_RESOURCE_READ",
            "master_notify": owner,
        }}}}),
    };
    vec![
        (
            "metrics",
            json!({"metrics": {"token_env": "REHEARSAL_METRICS"}}),
        ),
        (
            "region_health",
            json!({"region_health": {"access": "public"}}),
        ),
        ("internal_token_envs", tokens),
        ("internal_listen", json!({"internal_listen": second})),
    ]
}
/// Adds what `change` has to `file`, at any depth.
pub fn merge(file: &mut Value, change: &Value) {
    match change {
        Value::Object(fields) => {
            for (name, value) in fields {
                merge(&mut file[name], value);
            }
        }
        value => *file = value.clone(),
    }
}
