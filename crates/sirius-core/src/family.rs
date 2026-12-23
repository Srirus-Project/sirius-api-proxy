//! Protocol families: the game exists as separately developed lines, each with its own protobuf
//! definitions, login and CDN rules. Every difference is a question with a name, and every answer
//! names every family, so a new family cannot inherit the behaviour of another one.
use serde::{Deserialize, Serialize};

/// The serialized names are part of API answers, protocol bundles and their fingerprints.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Family {
    Jp,
    /// HK, EN and KR.
    Global,
    /// Reserved: nothing about it is verified, so it answers every question with no.
    Cn,
}
impl Family {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Jp => "jp",
            Self::Global => "global",
            Self::Cn => "cn",
        }
    }
    /// Whether this project has protobuf definitions of the family.
    pub fn has_protocol(self) -> bool {
        match self {
            Self::Jp | Self::Global => true,
            Self::Cn => false,
        }
    }
    /// Whether an account is an SDK identity that obtains its game credential with
    /// `PlayerLogin`. The other families use static game credentials.
    pub fn logs_in_through_sdk(self) -> bool {
        match self {
            Self::Global => true,
            Self::Jp | Self::Cn => false,
        }
    }
    /// Whether the game answers Whoami, which then confirms the account before its data is read.
    /// Global production has disabled it; there the login result is the identity.
    pub fn answers_whoami(self) -> bool {
        match self {
            Self::Jp => true,
            Self::Global | Self::Cn => false,
        }
    }
    /// Whether logins and authenticated calls name the SDK user in `x-player-bid`.
    pub fn sends_player_bid(self) -> bool {
        match self {
            Self::Global => true,
            Self::Jp | Self::Cn => false,
        }
    }
    /// Whether the Version body names a resource version that authenticated calls must repeat in
    /// `x-resource-version`.
    pub fn requires_resource_version(self) -> bool {
        match self {
            Self::Global => true,
            Self::Jp | Self::Cn => false,
        }
    }
    /// Whether the `x-asset-version` response header announces resource snapshots. Global always
    /// answers it with `unknown`.
    pub fn announces_snapshots_in_header(self) -> bool {
        match self {
            Self::Jp => true,
            Self::Global | Self::Cn => false,
        }
    }
    /// Whether resource snapshots are built from the Version body and the catalog `.hash` on the
    /// CDN.
    pub fn builds_snapshots_from_catalog(self) -> bool {
        match self {
            Self::Global => true,
            Self::Jp | Self::Cn => false,
        }
    }
    /// Whether the CDN was verified to serve without credentials.
    pub fn allows_anonymous_cdn(self) -> bool {
        match self {
            Self::Global => true,
            Self::Jp | Self::Cn => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Protocol, SDK login, Whoami, `x-player-bid`, resource version, snapshots from the header,
    /// snapshots from the catalog and anonymous CDN.
    fn answers(family: Family) -> [bool; 8] {
        [
            family.has_protocol(),
            family.logs_in_through_sdk(),
            family.answers_whoami(),
            family.sends_player_bid(),
            family.requires_resource_version(),
            family.announces_snapshots_in_header(),
            family.builds_snapshots_from_catalog(),
            family.allows_anonymous_cdn(),
        ]
    }

    #[test]
    fn every_family_answers_every_question() {
        assert_eq!(
            answers(Family::Jp),
            [true, false, true, false, false, true, false, false]
        );
        assert_eq!(
            answers(Family::Global),
            [true, true, false, true, true, false, true, true]
        );
        // Reserved, so neither the JP nor the Global answer applies to anything.
        assert_eq!(answers(Family::Cn), [false; 8]);
    }

    #[test]
    fn family_names_are_the_ones_in_answers_and_bundles() {
        for (family, name) in [
            (Family::Jp, "jp"),
            (Family::Global, "global"),
            (Family::Cn, "cn"),
        ] {
            assert_eq!(family.name(), name);
            assert_eq!(serde_json::to_value(family).unwrap(), name);
            assert_eq!(
                serde_json::from_value::<Family>(name.into()).unwrap(),
                family
            );
        }
        for bad in ["JP", "hk", "", "Global"] {
            assert!(serde_json::from_value::<Family>(bad.into()).is_err());
        }
    }
}
