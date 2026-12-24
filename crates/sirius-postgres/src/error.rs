//! The reasons for which a connection is not made.

/// Why a connection is refused before anything is sent. It repeats no value of the configuration
/// or the environment, and each user reports it as an error of its own configuration section.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("the database host must be a plain host name or IP address of at most 256 characters")]
    Host,
    #[error("the database port must not be 0")]
    Port,
    #[error("the database name must have 1 to 256 characters and no control characters")]
    Database,
    #[error("the database user must have 1 to 256 characters and no control characters")]
    Username,
    #[error("the name of the environment variable with the database password must have 1 to 128 letters, digits and underscores")]
    PasswordVariable,
    #[error("only a literal loopback IP without a root certificate may be used without TLS")]
    Plaintext,
    #[error("the root certificate must be a regular file of 1 byte to 1 MiB")]
    RootCertificate,
    /// The variable that would change the connection.
    #[error("the environment variable {0} must not be set for this database connection")]
    Environment(&'static str),
    #[error("the database password is missing, empty or longer than 4096 bytes")]
    Password,
}
impl Error {
    /// The setting that the refusal is about, under its name in the configuration sections.
    pub fn setting(&self) -> &'static str {
        match self {
            Self::Host | Self::Environment(_) => "host",
            Self::Port => "port",
            Self::Database => "database",
            Self::Username => "username",
            Self::PasswordVariable | Self::Password => "password_env",
            Self::Plaintext => "plaintext_loopback",
            Self::RootCertificate => "root_certificate",
        }
    }
}
