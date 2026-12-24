//! The kinds of calls and the headers that depend on them. No other module compares routes for that.
use sirius_core::{
    family::Family,
    rpc::{authenticated, PLAYER_LOGIN, VERSION},
};

/// What a call is to the game: who asks, and which versions the request may state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RpcKind {
    /// Names the versions that the other calls state.
    Version,
    /// Every other read that needs no account.
    Anonymous,
    /// A read as the player of an account.
    Authenticated,
    /// Exchanges the SDK identity of an account for a player.
    PlayerLogin,
}
/// When a request states the Master version, provided that one is known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MasterVersion {
    Always,
    /// Not while the game calls it stale. The call that fetches another one leaves it out, like the
    /// first Version call of every process.
    UnlessStale,
    Never,
}
/// The headers that not every request carries.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct HeaderRules {
    /// `x-master-version`
    pub(crate) master_version: MasterVersion,
    /// `x-resource-version`
    pub(crate) resource_version: bool,
    /// `x-player-id` and `x-player-credential`. A call that needs no account never sends them.
    pub(crate) player: bool,
    /// `x-player-bid`
    pub(crate) bid: bool,
}
impl RpcKind {
    pub(crate) fn of(route: &str) -> Self {
        match route {
            VERSION => Self::Version,
            PLAYER_LOGIN => Self::PlayerLogin,
            _ if authenticated(route) => Self::Authenticated,
            _ => Self::Anonymous,
        }
    }
    /// The only place that decides about these headers.
    pub(crate) fn headers(self, family: Family) -> HeaderRules {
        let (master_version, resource_version, player, bid) = match self {
            Self::Version => (MasterVersion::UnlessStale, false, false, false),
            Self::Anonymous => (MasterVersion::Always, false, false, false),
            Self::Authenticated => (
                MasterVersion::Always,
                family.requires_resource_version(),
                true,
                family.sends_player_bid(),
            ),
            // Like the login of the game client, which knows no version and no player yet.
            Self::PlayerLogin => (
                MasterVersion::Never,
                false,
                false,
                family.sends_player_bid(),
            ),
        };
        HeaderRules {
            master_version,
            resource_version,
            player,
            bid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_core::rpc::{contract_for_family, ANNOUNCEMENT, ANNOUNCEMENTS, SERVER_LIST};

    #[test]
    fn every_rpc_of_the_contracts_has_its_kind() {
        for family in [Family::Jp, Family::Global, Family::Cn] {
            for route in contract_for_family(family) {
                let expected = match *route {
                    VERSION => RpcKind::Version,
                    ANNOUNCEMENTS | ANNOUNCEMENT | SERVER_LIST => RpcKind::Anonymous,
                    PLAYER_LOGIN => RpcKind::PlayerLogin,
                    _ => RpcKind::Authenticated,
                };
                assert_eq!(RpcKind::of(route), expected, "{route}");
            }
        }
    }

    #[test]
    fn the_kind_and_the_family_decide_about_every_optional_header() {
        use MasterVersion::{Always, Never, UnlessStale};
        // Master version, resource version, player and credential, SDK user.
        let table = [
            (
                Family::Jp,
                [
                    (RpcKind::Version, (UnlessStale, false, false, false)),
                    (RpcKind::Anonymous, (Always, false, false, false)),
                    (RpcKind::Authenticated, (Always, false, true, false)),
                    (RpcKind::PlayerLogin, (Never, false, false, false)),
                ],
            ),
            (
                Family::Global,
                [
                    (RpcKind::Version, (UnlessStale, false, false, false)),
                    (RpcKind::Anonymous, (Always, false, false, false)),
                    (RpcKind::Authenticated, (Always, true, true, true)),
                    (RpcKind::PlayerLogin, (Never, false, false, true)),
                ],
            ),
        ];
        for (family, rows) in table {
            for (kind, (master_version, resource_version, player, bid)) in rows {
                let expected = HeaderRules {
                    master_version,
                    resource_version,
                    player,
                    bid,
                };
                assert_eq!(kind.headers(family), expected, "{family:?} {kind:?}");
            }
        }
    }
}
