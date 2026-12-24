//! Protocol bundles: compilation, fingerprints, the generated and the dynamic codec, the check of a
//! bundle against the RPC contract and of an answer against the bundle. Knows no transport and no
//! account.
//!
//! The build script generates the codecs of the shipped bundles. It compiles them with the same
//! source module as a running program, so both compute the same fingerprint for the same content.

mod bundle;
mod compatible;
mod contract;
mod error;
mod native;
mod servers;
mod source;
#[cfg(test)]
mod tests;
mod unknown;

pub use bundle::{Decoded, ProtocolBundle, ProtocolStatus};
pub use compatible::compatible;
pub use error::ProtocolError;
pub use servers::normalize_servers;
pub use source::SourceError;
pub use unknown::{Unknown, Unknowns};
/// For tests that look behind a bundle: its RPCs and the generated codec alone.
#[cfg(feature = "test-support")]
pub use {
    contract::method,
    native::{encode as native_encode, fingerprint as native_fingerprint},
};
