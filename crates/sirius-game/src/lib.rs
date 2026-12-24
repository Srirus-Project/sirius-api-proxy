//! Game access of one region: transport, version and snapshot state, accounts, logins, calls and
//! the health of the upstream path. Knows no Master store, router or client token.
//!
//! [`GameClient`] holds everything, and the modules below add its methods. A call goes through them
//! from top to bottom:
//!
//! - `queries` names the RPC of a public operation, `calls` runs one logical call: `precheck` looks
//!   into the response cache with a key from `cache_keys`, `version` provides the version headers.
//! - `accounts` chooses the account and judges it after the call, `login` obtains its session.
//! - `rpc` sends the request over `transport` and reads the answer; `path` and `path_health` keep
//!   account and network faults apart.
//! - `snapshot` and `catalog` derive the resource snapshot from the answers, and `unknown` finds what
//!   the protocol bundle does not define in them. `state` keeps what the answers said.
//!
//! `reload`, `status` and `keepalive` work beside the calls. [`metrics`] is what all of them count and
//! measure with. No credential, session or identity implements Debug, and none is logged or a label.

mod accounts;
mod cache_keys;
mod calls;
mod catalog;
mod client;
mod codes;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod keepalive;
mod kind;
mod login;
pub mod metrics;
mod path;
mod path_health;
mod player;
mod precheck;
mod queries;
mod reload;
mod rpc;
mod settings;
mod snapshot;
mod state;
mod status;
#[cfg(any(test, feature = "test-support"))]
mod test_hooks;
#[cfg(test)]
mod tests;
mod transport;
mod unknown;
mod upstream;
mod verdict;
mod version;

/// For the test that compares the bytes of all requests to other services.
#[cfg(any(test, feature = "test-support"))]
pub use catalog::fetch_catalog_hash;
pub use client::GameClient;
pub use settings::{
    protocol_directory, AccountConfig, GameSettings, LoginConfig, PoolPolicy,
    ResourceSnapshotConfig, UpstreamConfig, DEFAULT_PROTOCOL_DIRECTORY,
};
pub use status::Health;
pub use version::AnnouncedMaster;
