//! Region identity is independent of deployment environment and UI language.
//!
//! The Global Traditional-Chinese region is `hk`, the identifier the game itself uses (CDN
//! `/prod/hk_…`, `l12-prod-hk-…` endpoints, server list). Its pre-1.2.1 spelling is accepted
//! only as a deprecated alias when reading configuration and CLI arguments
//! ([`config_region`], [`Region::from_config_name`]) and when reading snapshot receipts and
//! Git state written by earlier builds ([`Region::from_recorded_name`]). It is never written,
//! served, routed or logged.
use crate::family::Family;
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    #[default]
    Jp,
    Hk,
    En,
    Kr,
    Cn,
}
/// Deprecated pre-1.2.1 spelling of [`Region::Hk`]; input-only (see the module docs).
const DEPRECATED_HK_ALIAS: &str = "tw";
static DEPRECATED_ALIAS_USED: AtomicBool = AtomicBool::new(false);
/// Whether configuration or CLI input in this process used the deprecated `hk` alias. The program
/// warns about it once, after logging is initialized.
pub fn deprecated_alias_used() -> bool {
    DEPRECATED_ALIAS_USED.load(Ordering::Relaxed)
}
/// Whether `name` is the deprecated alias of [`Region::Hk`] (for configuration map keys).
pub fn is_deprecated_alias(name: &str) -> bool {
    name == DEPRECATED_HK_ALIAS
}
/// Records configuration input that used the alias somewhere else than in [`config_region`].
pub fn note_deprecated_alias() {
    DEPRECATED_ALIAS_USED.store(true, Ordering::Relaxed);
}
/// `deserialize_with` for configuration fields: the canonical names plus the deprecated alias.
pub fn config_region<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Region, D::Error> {
    let name = String::deserialize(deserializer)?;
    Region::from_config_name(&name)
        .ok_or_else(|| serde::de::Error::unknown_variant(&name, &REGION_NAMES))
}
/// The canonical names in the order of [`Region::ALL`].
const REGION_NAMES: [&str; Region::ALL.len()] = {
    let mut names = [""; Region::ALL.len()];
    let mut next = 0;
    while next < names.len() {
        names[next] = Region::ALL[next].name();
        next += 1;
    }
    names
};
impl Region {
    /// Every region in the order in which it is listed to clients. The deprecated alias of `hk` is
    /// not a region.
    pub const ALL: [Self; 5] = [Self::Jp, Self::Hk, Self::En, Self::Kr, Self::Cn];
    /// Parse a configuration or CLI region name, accepting the deprecated alias of `hk`.
    pub fn from_config_name(name: &str) -> Option<Self> {
        if is_deprecated_alias(name) {
            note_deprecated_alias();
            return Some(Self::Hk);
        }
        Self::from_name(name)
    }
    /// Parse a region recorded by an earlier build (snapshot receipts, Git state). The
    /// deprecated alias is read as `hk`; it is never written back.
    pub fn from_recorded_name(name: &str) -> Option<Self> {
        if is_deprecated_alias(name) {
            return Some(Self::Hk);
        }
        Self::from_name(name)
    }
    /// Parse a canonical region name only.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|region| region.name() == name)
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Jp => "jp",
            Self::Hk => "hk",
            Self::En => "en",
            Self::Kr => "kr",
            Self::Cn => "cn",
        }
    }
    pub fn family(self) -> Family {
        match self {
            Self::Jp => Family::Jp,
            Self::Hk | Self::En | Self::Kr => Family::Global,
            Self::Cn => Family::Cn,
        }
    }
    pub fn area_id(self) -> Option<&'static str> {
        match self {
            Self::Hk => Some("2"),
            Self::En => Some("3"),
            Self::Kr => Some("4"),
            Self::Jp | Self::Cn => None,
        }
    }
    pub fn protocol_version(self) -> &'static str {
        match self {
            Self::Jp => "1.0.4",
            Self::Hk | Self::En | Self::Kr => "1.0.3",
            Self::Cn => "",
        }
    }
    pub fn matches_known_service(self, host: &str, path: &str) -> bool {
        let expected = if host.ends_with(".bang-dream-on.jp") {
            Some(Self::Jp)
        } else if host.ends_with(".gamerfusiontech.com") && host.contains("-prod-hk-") {
            Some(Self::Hk)
        } else if host.ends_with(".bilibiligame.net") && host.contains("-prod-va-") {
            Some(Self::En)
        } else if host.ends_with(".bilibiligame.net") && host.contains("-prod-kr-") {
            Some(Self::Kr)
        } else if host.ends_with(".bilibiligame.net") && host.contains("-prod-sg-patch-") {
            if path.starts_with("/prod/en_") {
                Some(Self::En)
            } else if path.starts_with("/prod/kr_") {
                Some(Self::Kr)
            } else {
                return false;
            }
        } else {
            None
        };
        expected.is_none_or(|region| region == self)
    }
    /// Regions whose Master pipeline (download, storage, registry, sync, notifications, Git
    /// and database publication) is verified. CN is reserved and never operational.
    pub fn master_supported(self) -> bool {
        !matches!(self, Self::Cn)
    }
    pub fn default_platform(self) -> Platform {
        if self == Self::Jp {
            Platform::Ios
        } else {
            Platform::Android
        }
    }
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum Platform {
    #[serde(rename = "iOS")]
    Ios,
    Android,
}
impl Platform {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ios => "iOS",
            Self::Android => "Android",
        }
    }
    pub fn header(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Name, family, area ID, bundled protocol version, default platform and Master support. A
    /// new region does not compile until it has a row here.
    fn row(
        region: Region,
    ) -> (
        &'static str,
        Family,
        Option<&'static str>,
        &'static str,
        &'static str,
        bool,
    ) {
        match region {
            Region::Jp => ("jp", Family::Jp, None, "1.0.4", "iOS", true),
            Region::Hk => ("hk", Family::Global, Some("2"), "1.0.3", "Android", true),
            Region::En => ("en", Family::Global, Some("3"), "1.0.3", "Android", true),
            Region::Kr => ("kr", Family::Global, Some("4"), "1.0.3", "Android", true),
            Region::Cn => ("cn", Family::Cn, None, "", "Android", false),
        }
    }

    #[test]
    fn every_region_has_its_policy_and_its_place_in_the_list() {
        assert_eq!(
            Region::ALL.map(Region::name),
            ["jp", "hk", "en", "kr", "cn"]
        );
        assert_eq!(REGION_NAMES, Region::ALL.map(Region::name));
        for region in Region::ALL {
            assert_eq!(
                (
                    region.name(),
                    region.family(),
                    region.area_id(),
                    region.protocol_version(),
                    region.default_platform().name(),
                    region.master_supported(),
                ),
                row(region)
            );
            assert_eq!(serde_json::to_value(region).unwrap(), region.name());
            assert_eq!(Region::from_name(region.name()), Some(region));
        }
        assert_eq!(Region::from_name("global"), None);
    }

    #[test]
    fn configuration_names_are_the_canonical_ones_and_the_alias() {
        for region in Region::ALL {
            assert_eq!(config_region(json!(region.name())).unwrap(), region);
        }
        assert_eq!(config_region(json!("tw")).unwrap(), Region::Hk);
        assert!(deprecated_alias_used());
        assert_eq!(Region::from_recorded_name("tw"), Some(Region::Hk));
        assert_eq!(Region::from_name("tw"), None);
        // The names in the message come from the list and never spell the alias.
        assert_eq!(
            config_region(json!("global")).unwrap_err().to_string(),
            "unknown variant `global`, expected one of `jp`, `hk`, `en`, `kr`, `cn`"
        );
    }

    /// The derived error names every variant, that of the configuration the regions in the list.
    #[test]
    fn no_variant_is_missing_in_the_list() {
        assert_eq!(
            serde_json::from_value::<Region>(json!("global"))
                .unwrap_err()
                .to_string(),
            config_region(json!("global")).unwrap_err().to_string()
        );
    }
}
