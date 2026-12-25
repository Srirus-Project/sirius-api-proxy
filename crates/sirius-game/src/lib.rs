//! Game access of one region: transport, version and snapshot state, accounts, logins, calls and
//! the health of the upstream path. Knows no Master store, router or client token.
//!
//! [`GameClient`] is what the other crates see. It puts the parts together that each own a concern
//! with its lock, and only its own modules know it. A module uses those above it in this list, never
//! those below:
//!
//! - Words and rules without a lock: `codes` of the game, the `kind` of a call and its headers, the
//!   `player` and the `verdict` about an account, `upstream` requests and how they end, the `cdn`
//!   and its `catalog`, the [`GameSettings`] in `settings`.
//! - [`metrics`] is what all parts count and measure with, `transport` the way to the game and
//!   `admission` the number of calls.
//! - `protocol` has the active bundle. `state` keeps what the answers said, `unknown` notes what the
//!   bundle does not define in them.
//! - `accounts` chooses the account and judges it after the call. `path` and `path_health` keep
//!   account and network faults apart.
//! - `version` keeps the version headers new, `snapshot` the resource snapshot.
//! - `rpc` sends a request and reads the answer. `login` obtains the session of an account with it.
//! - `flights` lets identical reads share an execution, `responses` stores their answers, `reload`
//!   replaces the bundle and the accounts.
//! - `client` puts them together and runs a logical call through them. [`keepalive`] works beside it.
//!
//! No credential, session or identity implements Debug, and none is logged or a label.

mod accounts;
mod admission;
mod catalog;
mod cdn;
mod client;
mod codes;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
mod flights;
pub mod keepalive;
mod kind;
mod login;
pub mod metrics;
mod path;
mod path_health;
mod player;
mod protocol;
mod reload;
mod responses;
mod rpc;
mod settings;
mod snapshot;
mod state;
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
pub use client::{AnnouncedMaster, GameClient, Health};
pub use settings::{
    protocol_directory, AccountConfig, GameSettings, LoginConfig, PoolPolicy,
    ResourceSnapshotConfig, UpstreamConfig, DEFAULT_PROTOCOL_DIRECTORY,
};
