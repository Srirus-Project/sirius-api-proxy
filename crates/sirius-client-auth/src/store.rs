//! The two tables of the issuing system: who a client is and which regions it may query.
use crate::config::{invalid, Database};
use sirius_core::error::AppError;
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool,
};
use std::time::Duration;
use tokio::sync::OnceCell;

pub(crate) struct Store {
    options: PgConnectOptions,
    connections: u32,
    timeout: Duration,
    pool: OnceCell<PgPool>,
}
pub(crate) struct User {
    pub credential: String,
    /// Whether the user may query the requested region.
    pub granted: bool,
}
impl Store {
    /// Performs no network I/O.
    pub(crate) fn new(database: &Database) -> Result<Self, AppError> {
        let timeout = Duration::from_secs(database.timeout_seconds);
        Ok(Self {
            options: database
                .connection()
                .options("sirius-client-auth", timeout)
                .map_err(|_| invalid())?,
            connections: database.max_connections,
            timeout,
            pool: Default::default(),
        })
    }
    async fn pool(&self) -> &PgPool {
        self.pool
            .get_or_init(|| async {
                PgPoolOptions::new()
                    .max_connections(self.connections)
                    .acquire_timeout(self.timeout)
                    .connect_lazy_with(self.options.clone())
            })
            .await
    }
    /// The user `uid`, if there is one. Every failure of the database is `AuthUnavailable`.
    pub(crate) async fn user(&self, uid: &str, region: &str) -> Result<Option<User>, AppError> {
        let pool = self.pool().await;
        let row: Option<(String, bool)> = tokio::time::timeout(
            self.timeout,
            sqlx::query_as(
                "SELECT u.credential, EXISTS (SELECT 1 FROM sirius_api_user_regions r \
                 WHERE r.user_id = u.id AND r.region = $2) \
                 FROM sirius_api_users u WHERE u.id = $1",
            )
            .bind(uid)
            .bind(region)
            .fetch_optional(pool),
        )
        .await
        .map_err(|_| AppError::AuthUnavailable)?
        .map_err(|_| AppError::AuthUnavailable)?;
        Ok(row.map(|(credential, granted)| User {
            credential,
            granted,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sirius_testkit::env::TempEnv;
    use sqlx::postgres::PgSslMode;

    /// Two exchanged settings would still be a valid connection, only to another place.
    #[tokio::test]
    async fn every_user_store_setting_reaches_its_connection() {
        let password = TempEnv::new("SIRIUS_CLIENT_STORE", "client-store-password");
        let read = |rest: &str| {
            let name = password.name();
            let database: Database = yaml_serde::from_str(&format!(
                "host: 127.0.0.2\ndatabase: clients\nusername: reader\npassword_env: {name}\n{rest}"
            ))
            .unwrap();
            Store::new(&database).unwrap()
        };
        let store =
            read("port: 5433\nplaintext_loopback: true\ntimeout_seconds: 7\nmax_connections: 3\n");
        let options = &store.options;
        assert_eq!(options.get_host(), "127.0.0.2");
        assert_eq!(options.get_port(), 5433);
        assert_eq!(options.get_database(), Some("clients"));
        assert_eq!(options.get_username(), "reader");
        assert_eq!(options.get_application_name(), Some("sirius-client-auth"));
        assert!(matches!(options.get_ssl_mode(), PgSslMode::Disable));
        assert_eq!(
            options.get_options(),
            Some("-c statement_timeout=7000 -c lock_timeout=7000")
        );
        let pool = store.pool().await.options();
        assert_eq!(pool.get_max_connections(), 3);
        assert_eq!(pool.get_acquire_timeout(), Duration::from_secs(7));

        let store = read("");
        assert_eq!(store.options.get_port(), 5432);
        assert!(matches!(
            store.options.get_ssl_mode(),
            PgSslMode::VerifyFull
        ));
        assert_eq!((store.connections, store.timeout.as_secs()), (4, 10));
    }
}
