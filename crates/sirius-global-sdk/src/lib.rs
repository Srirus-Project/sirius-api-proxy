//! The OneSDK client of the Global regions: device and signing rules, the shared session with its
//! private state file, identity files and their first creation. Knows no game RPC.
//!
//! No identity, device, session or client implements Debug, and nothing here logs identities, tokens,
//! request or response contents.

mod bootstrap;
mod client;
mod device;
mod error;
mod id_token;
mod identity;
mod origin;
mod private;
mod session;
mod session_file;
mod session_store;
mod signing;
#[cfg(test)]
mod tests;

pub use bootstrap::{bootstrap, BootstrapOptions};
pub use client::SdkClient;
pub use device::Device;
pub use error::{SdkError, CAPTCHA_CODE};
pub use identity::{Identity, SdkAccount};
pub use origin::{OriginPolicy, DEFAULT_SDK_ORIGIN};
pub use session::SdkSession;
pub use session_file::Refusal;
pub use session_store::SdkSessions;
/// For tests that look at the requests of the program.
#[cfg(any(test, feature = "test-support"))]
pub use {
    client::{CACHE_LOGIN, TOURIST_LOGIN},
    signing::sign,
};
