//! Access to one game region: calls, versions, accounts, logins and snapshots.

mod accounts;
mod announced_master;
mod calls;
mod catalog;
mod connector;
mod global_accounts;
mod login_config;
mod path_faults;
mod path_health;
mod player_login;
mod protocol_reload;
mod response_cache;
mod settings;
mod snapshot;
mod transport;
mod version;

use std::collections::BTreeMap;

fn memory_cache(ttl_ms: u64) -> crate::response_cache::Config {
    crate::response_cache::Config::Memory {
        stale_while_revalidate_ms: 0,
        route_ttl_ms: BTreeMap::new(),
        ttl_ms,
        max_entries: 4,
        max_bytes: 8192,
        max_entry_bytes: 4096,
    }
}

fn proxy_policy(url: &str) -> crate::game_settings::UpstreamConfig {
    let name = format!("TEST_PROXY_{}", uuid::Uuid::new_v4().simple());
    std::env::set_var(&name, url);
    crate::game_settings::UpstreamConfig {
        proxy_url_env: Some(name),
        ..Default::default()
    }
}
