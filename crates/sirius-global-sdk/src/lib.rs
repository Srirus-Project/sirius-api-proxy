//! The OneSDK client of the Global regions: device and signing rules, the shared session with its
//! private state file, identity files and their first creation. Knows no game RPC.
//!
//! No identity, device, session or client implements Debug, and nothing here logs identities, tokens,
//! request or response contents.

mod client;
mod device;
mod error;
mod identity;
mod origin;
mod signing;
#[cfg(test)]
mod tests;

pub use client::SdkClient;
pub use device::Device;
pub use error::{SdkError, CAPTCHA_CODE};
pub use identity::SdkAccount;
pub use origin::{OriginPolicy, DEFAULT_SDK_ORIGIN};
/// For tests that look at the requests of the program.
#[cfg(any(test, feature = "test-support"))]
pub use {
    client::{CACHE_LOGIN, TOURIST_LOGIN},
    signing::sign,
};
