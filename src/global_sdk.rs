//! The old path of the OneSDK client, until its last user names `sirius-global-sdk` itself.
#[cfg(test)]
pub(crate) use sirius_global_sdk::CACHE_LOGIN;
pub use sirius_global_sdk::{
    Device, OriginPolicy, SdkAccount, SdkClient, SdkError, CAPTCHA_CODE, DEFAULT_SDK_ORIGIN,
};
