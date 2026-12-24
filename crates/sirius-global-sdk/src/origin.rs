//! The SDK servers a client may talk to.

/// The only SDK origins requests may target.
const SDK_ORIGINS: [&str; 3] = [
    "https://l11-sdk-login-intl.biligame.net",
    "https://l12-sdk-login-intl.biligame.net",
    "https://l13-sdk-login-intl.biligame.net",
];
pub const DEFAULT_SDK_ORIGIN: &str = SDK_ORIGINS[0];

/// Which SDK origins are accepted. This is a parameter and not a setting: configuration checks,
/// the commands and the clients of a service always pass `Official`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginPolicy {
    /// Only the three official origins, over HTTPS.
    Official,
    /// Also a plain HTTP mock on 127.0.0.1, for the constructors of tests. The released program is
    /// built without `test-support`, so nothing in it can ask for this.
    #[cfg(any(test, feature = "test-support"))]
    Loopback,
}
impl OriginPolicy {
    pub fn allows(self, origin: &str) -> bool {
        let official = SDK_ORIGINS.contains(&origin);
        match self {
            Self::Official => official,
            #[cfg(any(test, feature = "test-support"))]
            Self::Loopback => official || origin.starts_with("http://127.0.0.1:"),
        }
    }
}
