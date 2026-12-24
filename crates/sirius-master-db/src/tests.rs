//! Settings, tables, publication, migration and reads. The ignored tests need a PostgreSQL server.

mod history;
mod migration;
mod publication;
mod schema;
mod settings;

use crate::{fixtures::local_config, Config};
use sirius_testkit::postgres;

/// Valid settings for tests that reach no server or name another port.
fn master_database_config() -> Config {
    local_config(postgres::DATABASE, postgres::USER, postgres::PASSWORD_ENV)
}
/// The server of the ignored tests.
fn test_database() -> Config {
    let mut config = master_database_config();
    config.port = postgres::port();
    config
}
