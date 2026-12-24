//! What an internal token is for.
//!
//! The internal token of a service opens every internal route, also those with the data of the accounts.
//! Two of the routes are there for another service, which needs nothing else. Each of the two also takes
//! a token of its own, so that whoever finds it can do this one thing.

/// Something that an internal token can be for alone. The table of the routes and their tokens is
/// [`route`](Self::route): a service mounts the route of each capability there and lets
/// [`InternalTokens::opening`] pass, and every other internal route takes only the full token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    /// To read which resources the game has now. An asset updater does that.
    ResourceRead,
    /// To announce a new Master snapshot. An owner of Master data does that.
    MasterNotify,
}
impl Capability {
    pub const ALL: [Self; 2] = [Self::ResourceRead, Self::MasterNotify];
    /// How a configuration names it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ResourceRead => "resource_read",
            Self::MasterNotify => "master_notify",
        }
    }
    /// The one route that it opens, below the prefix of the internal routes.
    pub const fn route(self) -> &'static str {
        match self {
            Self::ResourceRead => "/resources/snapshot",
            Self::MasterNotify => "/master-data/sync",
        }
    }
}

/// The tokens that open internal routes of one region. Deliberately not Debug.
#[derive(Clone)]
pub struct InternalTokens {
    full: String,
    narrow: Vec<(Capability, String)>,
}
impl InternalTokens {
    /// `full` opens every route, each of `narrow` only the one of its capability.
    pub fn new(full: String, narrow: Vec<(Capability, String)>) -> Self {
        Self { full, narrow }
    }
    pub fn full(&self) -> &str {
        &self.full
    }
    /// The tokens for the route of `capability`.
    pub fn opening(&self, capability: Capability) -> impl Iterator<Item = &str> {
        let narrow = self.narrow.iter().filter(move |(c, _)| *c == capability);
        [self.full()]
            .into_iter()
            .chain(narrow.map(|(_, token)| &**token))
    }
    /// The capabilities that have a token of their own.
    pub fn narrowed(&self) -> impl Iterator<Item = Capability> + '_ {
        self.narrow.iter().map(|(capability, _)| *capability)
    }
}
/// The tokens of a service without narrow ones.
impl From<String> for InternalTokens {
    fn from(full: String) -> Self {
        Self::new(full, Vec::new())
    }
}

#[test]
fn a_narrow_token_opens_the_route_of_its_capability_beside_the_full_one() {
    use Capability::{MasterNotify, ResourceRead};
    let opening = |tokens: &InternalTokens| {
        Capability::ALL.map(|c| tokens.opening(c).map(str::to_owned).collect::<Vec<_>>())
    };
    let tokens = InternalTokens::from("full".to_owned());
    assert_eq!(opening(&tokens), [["full"], ["full"]]);
    assert_eq!(tokens.narrowed().count(), 0);

    let tokens = InternalTokens::new("full".into(), vec![(MasterNotify, "notify".into())]);
    assert_eq!(opening(&tokens), [vec!["full"], vec!["full", "notify"]]);
    assert_eq!(Vec::from_iter(tokens.narrowed()), [MasterNotify]);

    let read = (ResourceRead, "read".to_owned());
    let tokens = InternalTokens::new("full".into(), vec![(MasterNotify, "notify".into()), read]);
    assert_eq!(opening(&tokens), [["full", "read"], ["full", "notify"]]);
    assert_eq!(tokens.full(), "full");
}
