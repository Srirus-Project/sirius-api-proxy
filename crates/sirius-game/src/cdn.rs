//! The CDN that the game names, and the configured credentials for it.
use crate::settings::GameSettings;
use sirius_core::secret::secret;
use std::{collections::BTreeMap, sync::Arc};

/// The CDN as the answers announced it. What an answer leaves out is as before.
#[derive(Clone)]
pub(crate) struct Cdn {
    pub(crate) root: String,
    /// Whether the configured credential of `root` is the one that the game uses.
    pub(crate) credential_valid: bool,
}
/// The configured passwords by root. A root whose variable cannot be read has none.
///
/// Deliberately not Debug or Serialize.
#[derive(Clone)]
pub(crate) struct CdnCredentials(Arc<BTreeMap<String, String>>);
impl CdnCredentials {
    pub(crate) fn load(settings: &GameSettings) -> Self {
        let named = settings.cdn_credential_env.iter();
        let known = named.filter_map(|(root, name)| Some((root.clone(), secret(name).ok()?)));
        Self(Arc::new(known.collect()))
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// What is assumed before the game has named a CDN.
    pub(crate) fn unconfirmed(&self, root: &str) -> Cdn {
        Cdn {
            root: root.into(),
            credential_valid: self.0.contains_key(root),
        }
    }
    /// Whether `credential` is the configured one of `root`.
    pub(crate) fn approves(&self, root: &str, credential: &str) -> bool {
        self.0.get(root).is_some_and(|known| known == credential)
    }
    /// The password for `cdn`, unless the game uses another one.
    pub(crate) fn password(&self, cdn: &Cdn) -> Option<&str> {
        let password = self.0.get(&cdn.root).filter(|_| cdn.credential_valid);
        password.map(String::as_str)
    }
    #[cfg(test)]
    pub(crate) fn of<const N: usize>(known: [(&str, &str); N]) -> Self {
        let known = known.map(|(root, password)| (root.into(), password.into()));
        Self(Arc::new(BTreeMap::from(known)))
    }
}
