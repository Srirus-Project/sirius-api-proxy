//! The isolated PostgreSQL server of the tests that are ignored without one.

pub const PORT_ENV: &str = "SIRIUS_TEST_POSTGRES_PORT";
/// Settings name a variable for the password, so the tests can name this one.
pub const PASSWORD_ENV: &str = "SIRIUS_TEST_POSTGRES_PASSWORD";
pub const HOST: &str = "127.0.0.1";
pub const DATABASE: &str = "sirius_test";
pub const USER: &str = "postgres";

/// The port of the server. Use it together with [`POSTGRES_TEST_LOCK`](crate::locks::POSTGRES_TEST_LOCK).
pub fn port() -> u16 {
    let port = std::env::var(PORT_ENV).unwrap_or_else(|_| panic!("this test needs {PORT_ENV}"));
    port.parse()
        .unwrap_or_else(|_| panic!("{PORT_ENV} is not a port"))
}
