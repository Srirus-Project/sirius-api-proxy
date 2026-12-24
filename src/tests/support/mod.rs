//! Shared test support. The fakes live in `sirius-testkit` and keep their names here; `builders`
//! makes configurations, clients and stores out of types of this crate.

mod builders;

pub(crate) use builders::{
    config::*, dispatch::*, global, http::*, master::*, peer::*, producer::*, registry::*,
};
pub(crate) use sirius_testkit::{
    cdn::*, files::*, game_server::*, git::*, http::*, locks::*, peer::*, protocol::*, proxy::*,
    relay::*, replies::*, sdk, tls::*,
};

/// The testkit cannot ask the program for its defaults, so it repeats them.
#[test]
fn testkit_finds_the_default_protocol_bundles() {
    use sirius_testkit::paths::{protocol_directory, workspace_root};
    for (family, default) in [
        ("jp", crate::config::default_protocol_directory()),
        ("global", crate::config::default_global_protocol_directory()),
    ] {
        assert_eq!(protocol_directory(family), workspace_root().join(default));
    }
}
