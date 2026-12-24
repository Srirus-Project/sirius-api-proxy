//! Failures of SDK requests.

/// The SDK asks for an interactive CAPTCHA; automation must stop.
pub const CAPTCHA_CODE: i64 = 200007;

/// SDK failure classes. None carries response text, identities or tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SdkError {
    /// Invalid origin, key or client configuration.
    #[error("SDK configuration is invalid")]
    Config,
    /// Code 200007: an interactive CAPTCHA is required. Never automated.
    #[error("SDK requires CAPTCHA; finish verification in the official client")]
    Captcha,
    /// Any other nonzero SDK code.
    #[error("SDK refused the request: code={0}")]
    Refused(i64),
    /// Missing identity, or `cache.login` answered for a different uid.
    #[error("SDK response identity is missing or changed")]
    Identity,
    /// Connection failure or timeout; the outcome is unknown.
    #[error("SDK transport failed; the outcome is unknown and the request is not repeated")]
    Transport,
    /// Non-200 status, redirect, oversized or malformed response.
    #[error("SDK response is invalid")]
    Protocol,
}
impl SdkError {
    /// Stable application-style code for status and logs.
    pub fn code(self) -> &'static str {
        match self {
            Self::Config => "SDK_CONFIG",
            Self::Captcha => "SDK_CAPTCHA",
            Self::Refused(_) => "SDK_REFUSED",
            Self::Identity => "SDK_IDENTITY",
            Self::Transport => "SDK_TRANSPORT",
            Self::Protocol => "SDK_PROTOCOL",
        }
    }
    /// The SDK's numeric refusal code. It is not secret and tells an operator why the SDK
    /// refused (for example an invalidated access key versus a risk-control block).
    pub fn sdk_code(self) -> Option<i64> {
        match self {
            Self::Refused(code) => Some(code),
            _ => None,
        }
    }
    /// Transient failures count toward the SDK path health and never cool an account; all
    /// others need an operator.
    pub fn transient(self) -> bool {
        matches!(self, Self::Transport | Self::Protocol)
    }
}
