//! Shared test support. `fakes` knows no type of this crate, `builders` does. Tests import both
//! through this module.

mod builders;
mod fakes;

pub(crate) use builders::{
    config::*, dispatch::*, global, http::*, master::*, peer::*, producer::*, protocol::*,
    registry::*, sdk,
};
pub(crate) use fakes::{
    cdn::*, files::*, game::*, git::*, http::*, locks::*, proto::*, relay::*, replies::*, tls::*,
};
