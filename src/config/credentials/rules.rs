//! The table of the credentials that may be the same, and the comparison that it needs.
//!
//! What 1.3.7 refused is still refused. Everything else that turns out to be shared and is not known
//! to be harmless is only reported, because a running deployment may have it.
use super::{
    refs::{Kind, SecretRef},
    secret::Secret,
};
use sirius_internal::capability::Capability;
use Compare::{Inner, InnerOther, InnerOwn, Values};
use Place::{Anywhere, OtherRegion, SameRegion};

/// Where two credentials have to be for a rule about them.
#[derive(Clone, Copy)]
enum Place {
    Anywhere,
    SameRegion,
    OtherRegion,
}
/// What a refusal compares. A header line and a password in it are not the same text, but they are
/// the same secret.
#[derive(Clone, Copy)]
enum Compare {
    /// The one value with the other.
    Values,
    /// Every credential inside the first one with the other.
    InnerOwn,
    /// The first one with every credential inside the other.
    InnerOther,
    /// Every credential inside the one with every one inside the other.
    Inner,
}
struct Refusal(&'static [Kind], &'static [Kind], Place, Compare);
struct Permission(&'static [Kind], &'static [Kind], Place);

/// The rules of one configuration.
pub(super) struct Rules {
    refused: &'static [Refusal],
    permitted: &'static [Permission],
}
/// What the rules say about two credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// They differ, or may be equal.
    Fine,
    /// They are equal, which no rule foresees.
    Reused,
    /// They are equal and must not be.
    Refused,
}

/// For one purpose each: neither a consumer, nor a Git remote, a database or the client
/// authorization of the region may have one of them.
pub(super) const PROTECTED: &[Kind] = &[
    Kind::Public,
    Kind::Internal,
    RESOURCE_READ,
    MASTER_NOTIFY,
    Kind::Peer,
    Kind::Cdn,
    Kind::Account,
    Kind::Owner,
    Kind::Updater,
    Kind::Node,
    Kind::GameProxy,
    Kind::CdnUser,
    Kind::MasterKey,
    Kind::MasterIv,
    Kind::CdnProxy,
];
const RESOURCE_READ: Kind = Kind::Narrow(Capability::ResourceRead);
const MASTER_NOTIFY: Kind = Kind::Narrow(Capability::MasterNotify);
const NARROW: &[Kind] = &[RESOURCE_READ, MASTER_NOTIFY];
/// Every kind that is a secret, but the tokens that 1.3.7 did not have: the narrow ones and the one for
/// the metrics.
const ALL: &[Kind] = &[
    Kind::Public,
    Kind::Internal,
    Kind::Peer,
    Kind::ClientKey,
    Kind::ClientDatabase,
    Kind::Node,
    Kind::Updater,
    Kind::Owner,
    Kind::Consumer,
    Kind::Git,
    Kind::GitProxy,
    Kind::Database,
    Kind::Cdn,
    Kind::CdnUser,
    Kind::CdnProxy,
    Kind::SnapshotUser,
    Kind::SnapshotProxy,
    Kind::MasterKey,
    Kind::MasterIv,
    Kind::Account,
    Kind::SdkKey,
    Kind::GameProxy,
    Kind::Cache,
];
const USERS: &[Kind] = &[Kind::CdnUser, Kind::SnapshotUser];
const PROXIES: &[Kind] = &[
    Kind::GameProxy,
    Kind::CdnProxy,
    Kind::SnapshotProxy,
    Kind::GitProxy,
];
const MASTER: &[Kind] = &[Kind::MasterKey, Kind::MasterIv];
const DATABASES: &[Kind] = &[Kind::Database, Kind::ClientDatabase];

/// All regions of a deployment.
pub(super) const DEPLOYMENT: Rules = Rules {
    refused: &[
        // An API bearer must not acquire internal privileges in any configured region.
        Refusal(&[Kind::Public], &[Kind::Internal], Anywhere, Values),
        // The token for other nodes is for one region and for nothing else.
        Refusal(
            &[Kind::Peer],
            &[
                Kind::Public,
                Kind::Internal,
                Kind::Cdn,
                Kind::Account,
                Kind::Updater,
            ],
            Anywhere,
            Values,
        ),
        Refusal(&[Kind::Peer], &[Kind::Peer], OtherRegion, Values),
        Refusal(
            &[Kind::Updater],
            &[Kind::Public, Kind::Internal, Kind::Cdn],
            Anywhere,
            Values,
        ),
        Refusal(
            &[Kind::Node],
            &[
                Kind::Public,
                Kind::Internal,
                Kind::Cdn,
                Kind::Account,
                Kind::Updater,
            ],
            Anywhere,
            Values,
        ),
        Refusal(
            &[Kind::Node],
            &[Kind::Node, Kind::Peer],
            OtherRegion,
            Values,
        ),
        Refusal(
            &[Kind::Owner],
            &[
                Kind::Internal,
                Kind::Peer,
                Kind::Node,
                Kind::Cdn,
                Kind::Account,
                Kind::Updater,
            ],
            Anywhere,
            Values,
        ),
        Refusal(&[Kind::Consumer], PROTECTED, Anywhere, Values),
        Refusal(&[Kind::Consumer], &[Kind::Consumer], OtherRegion, Values),
        // The token or the password inside the header counts, not just the header.
        Refusal(&[Kind::Git], PROTECTED, Anywhere, InnerOwn),
        Refusal(&[Kind::Git], &[Kind::Consumer], Anywhere, InnerOwn),
        Refusal(&[Kind::Git], &[Kind::Git], OtherRegion, Inner),
        Refusal(&[Kind::Database], PROTECTED, Anywhere, InnerOther),
        Refusal(
            &[Kind::Database],
            &[Kind::Consumer, Kind::Git, Kind::GitProxy],
            Anywhere,
            InnerOther,
        ),
        Refusal(&[Kind::Metrics], ALL, Anywhere, InnerOther),
        Refusal(&[Kind::Metrics], NARROW, Anywhere, Values),
        // Whoever has one of them can do the one thing alone.
        Refusal(NARROW, ALL, Anywhere, InnerOther),
        Refusal(&[RESOURCE_READ], &[MASTER_NOTIFY], Anywhere, Values),
        Refusal(
            &[Kind::ClientKey, Kind::ClientDatabase],
            PROTECTED,
            SameRegion,
            Values,
        ),
        Refusal(
            &[Kind::ClientKey],
            &[Kind::ClientDatabase],
            SameRegion,
            Values,
        ),
    ],
    permitted: &[
        Permission(&[Kind::Public], &[Kind::Public], Anywhere),
        Permission(&[Kind::Internal], &[Kind::Internal], Anywhere),
        // The other service may be the same one for several regions.
        Permission(&[RESOURCE_READ], &[RESOURCE_READ], Anywhere),
        Permission(&[MASTER_NOTIFY], &[MASTER_NOTIFY], Anywhere),
        Permission(&[Kind::Updater], &[Kind::Updater], Anywhere),
        // The owner takes its API token on its public routes.
        Permission(&[Kind::Owner], &[Kind::Owner, Kind::Public], Anywhere),
        // The nodes of a region may all take the token that this node takes itself.
        Permission(&[Kind::Node], &[Kind::Node, Kind::Peer], SameRegion),
        Permission(&[Kind::Consumer], &[Kind::Consumer], SameRegion),
        Permission(DATABASES, DATABASES, Anywhere),
        Permission(&[Kind::ClientKey], &[Kind::ClientKey], Anywhere),
        Permission(&[Kind::Cdn], &[Kind::Cdn], Anywhere),
        Permission(USERS, USERS, Anywhere),
        Permission(MASTER, MASTER, Anywhere),
        Permission(&[Kind::Account], &[Kind::Account], Anywhere),
        Permission(&[Kind::SdkKey], &[Kind::SdkKey], Anywhere),
        Permission(PROXIES, PROXIES, Anywhere),
        Permission(&[Kind::Cache], &[Kind::Cache], Anywhere),
    ],
};
/// What a registry has, but the credentials for its consumers.
const OWN: &[Kind] = &[
    Kind::Public,
    Kind::Internal,
    MASTER_NOTIFY,
    Kind::Owner,
    Kind::Metrics,
    Kind::Database,
];
/// A standalone registry: only its consumers may share a credential.
pub(super) const REGISTRY: Rules = Rules {
    refused: &[
        Refusal(OWN, OWN, Anywhere, Values),
        Refusal(OWN, &[Kind::Consumer], Anywhere, Values),
    ],
    permitted: &[Permission(&[Kind::Consumer], &[Kind::Consumer], Anywhere)],
};

impl Place {
    fn holds(self, one: &SecretRef, other: &SecretRef) -> bool {
        match self {
            Self::Anywhere => true,
            Self::SameRegion => one.region == other.region,
            Self::OtherRegion => one.region != other.region,
        }
    }
}
/// A setting and what its variable holds.
type Side<'a> = (&'a SecretRef, &'a Secret);

impl Refusal {
    fn applies(&self, (a, own): Side<'_>, (b, other): Side<'_>) -> bool {
        let Self(first, second, place, compare) = self;
        let about = first.contains(&a.kind) && second.contains(&b.kind) && place.holds(a, b);
        about
            && match compare {
                Values => own.value() == other.value(),
                InnerOwn => own.lines().iter().any(|line| line == other.value()),
                InnerOther => other.all().iter().any(|held| held == own.value()),
                Inner => own.lines().iter().any(|line| other.lines().contains(line)),
            }
    }
}
impl Permission {
    fn applies(&self, (a, _): Side<'_>, (b, _): Side<'_>) -> bool {
        let Self(first, second, place) = self;
        first.contains(&a.kind) && second.contains(&b.kind) && place.holds(a, b)
    }
}
impl Rules {
    pub(super) fn judge(&self, one: Side<'_>, other: Side<'_>) -> Verdict {
        let mut refused = self.refused.iter();
        if refused.any(|rule| rule.applies(one, other) || rule.applies(other, one)) {
            return Verdict::Refused;
        }
        let mut permitted = self.permitted.iter();
        if permitted.any(|rule| rule.applies(one, other) || rule.applies(other, one)) {
            return Verdict::Fine;
        }
        match one.1.all().iter().any(|held| other.1.all().contains(held)) {
            true => Verdict::Reused,
            false => Verdict::Fine,
        }
    }
}
