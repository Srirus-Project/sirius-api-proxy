//! The connection of a publication or a migration.

use crate::{Config, Error};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{future::Future, time::Duration};

/// Runs `work` on a connection of its own. `timeout_seconds` covers connecting, the work and
/// closing together. A transaction that is still open when time is up or the caller gives up is
/// rolled back.
pub(crate) async fn run<T, F>(config: &Config, work: impl FnOnce(PgPool) -> F) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>>,
{
    let options = config.options()?;
    let duration = Duration::from_secs(config.timeout_seconds);
    tokio::time::timeout(duration, async {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(duration)
            .connect_with(options)
            .await
            .map_err(|_| Error::Database)?;
        let result = work(pool.clone()).await;
        pool.close().await;
        result
    })
    .await
    .map_err(|_| Error::Timeout)?
}
