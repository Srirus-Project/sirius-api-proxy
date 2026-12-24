//! Protocol bundles: compilation, fingerprints, the generated and the dynamic codec and the check of
//! a bundle against the RPC contract. Knows no transport and no account.
//!
//! The build script generates the codecs of the shipped bundles. It compiles them with the same
//! source module as a running program, so both compute the same fingerprint for the same content.

mod bundle;
mod compatible;
mod contract;
mod native;
mod servers;
mod source;
#[cfg(test)]
mod tests;

pub use bundle::{ProtocolBundle, ProtocolStatus};
pub use compatible::compatible;
pub use servers::normalize_servers;
/// For tests that look behind a bundle: its RPCs and the generated codec alone.
#[cfg(feature = "test-support")]
pub use {
    contract::method,
    native::{encode as native_encode, fingerprint as native_fingerprint},
};
