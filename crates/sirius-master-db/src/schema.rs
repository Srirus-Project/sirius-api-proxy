//! The tables of the mirror and the start of every transaction that writes them.
//!
//! Other releases read and write the same tables, also at the same time. The text of the
//! statements, the number of the lock and the key of a scope must therefore stay as they are.
//!
//! A writer creates what is missing in the transaction of its publication, so a first publication
//! appears as a whole or not at all. Every lock of a statement here lasts until that commit, even
//! when the statement finds nothing to do: `CREATE INDEX IF NOT EXISTS` blocks the other writers of
//! its table and autovacuum. [`begin`] therefore asks the catalog first and runs no statement in a
//! database that has everything.
//!
//! A change of tables that already hold data needs more than another line in [`TABLES`]:
//!
//! - Add whatever the change creates to [`COMPLETE`], or no existing database will get it.
//! - Give every step a transaction of its own, so that no lock outlives its statement, and look
//!   each one up in the catalog first, so that an interrupted change can be repeated.
//! - `ADD COLUMN` changes only the catalog, but under an exclusive lock: while it waits for a long
//!   read, every later read queues behind it. Bound that wait with a `lock_timeout` of a few seconds
//!   and try again later.
//! - Build an index on a filled table with `CREATE INDEX CONCURRENTLY`, which cannot run in a
//!   transaction, waits for every older one without a `lock_timeout`, and leaves an invalid index
//!   behind when it is interrupted. Drop that one first.
//! - Let only one process at a time make the change, under an advisory lock.

use crate::Error;
use sirius_core::scope::Scope;
use sqlx::{PgPool, Postgres, Transaction};

// 1.3.0 added nullable per-event metadata to history (no backfill). Tables created by 1.2.x
// are upgraded once: ALTER TABLE takes an exclusive lock even when every column exists, so it
// only runs while a column is missing.
const TABLES: &str = "
CREATE TABLE IF NOT EXISTS public.sirius_master_snapshots (
 scope TEXT NOT NULL, content_hash TEXT NOT NULL, manifest BYTEA NOT NULL,
 touched BIGINT NOT NULL, PRIMARY KEY(scope, content_hash));
CREATE TABLE IF NOT EXISTS public.sirius_master_documents (
 scope TEXT NOT NULL, content_hash TEXT NOT NULL, name TEXT NOT NULL,
 sha256 TEXT NOT NULL, bytes BYTEA NOT NULL, document JSONB NOT NULL,
 PRIMARY KEY(scope, content_hash, name), FOREIGN KEY(scope, content_hash)
 REFERENCES public.sirius_master_snapshots(scope, content_hash) ON DELETE CASCADE);
CREATE INDEX IF NOT EXISTS sirius_master_documents_json ON public.sirius_master_documents USING GIN(document);
CREATE TABLE IF NOT EXISTS public.sirius_master_history (
 id BIGSERIAL PRIMARY KEY, scope TEXT NOT NULL, content_hash TEXT NOT NULL,
 published_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
 version TEXT, resource_version TEXT, file_count BIGINT, total_size BIGINT);
CREATE INDEX IF NOT EXISTS sirius_master_history_scope ON public.sirius_master_history(scope,id DESC);
DO $$ BEGIN
 IF (SELECT count(*) FROM pg_attribute WHERE attrelid='public.sirius_master_history'::regclass
  AND attname IN ('version','resource_version','file_count','total_size') AND NOT attisdropped) < 4 THEN
  ALTER TABLE public.sirius_master_history ADD COLUMN IF NOT EXISTS version TEXT,
   ADD COLUMN IF NOT EXISTS resource_version TEXT, ADD COLUMN IF NOT EXISTS file_count BIGINT,
   ADD COLUMN IF NOT EXISTS total_size BIGINT;
 END IF;
END $$;
CREATE TABLE IF NOT EXISTS public.sirius_master_current (
 scope TEXT PRIMARY KEY, content_hash TEXT NOT NULL,
 FOREIGN KEY(scope, content_hash) REFERENCES public.sirius_master_snapshots(scope, content_hash));
";
/// Whether [`TABLES`] has nothing left to do. It looks for exactly what those statements add when it
/// is missing: every relation by its name, as `IF NOT EXISTS` does, and the columns of 1.3.0.
const COMPLETE: &str = "
SELECT (SELECT count(*) FROM pg_catalog.pg_class c
  JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
  WHERE n.nspname='public' AND c.relname IN ('sirius_master_snapshots','sirius_master_documents',
   'sirius_master_documents_json','sirius_master_history','sirius_master_history_scope',
   'sirius_master_current'))=6
 AND (SELECT count(*) FROM pg_catalog.pg_attribute
  WHERE attrelid=pg_catalog.to_regclass('public.sirius_master_history') AND NOT attisdropped
   AND attname IN ('version','resource_version','file_count','total_size'))=4
";
/// One row for each scope that was filled from the file history.
const MIGRATIONS: &str = "
CREATE TABLE IF NOT EXISTS public.sirius_master_migrations (
 scope TEXT PRIMARY KEY, source_hash TEXT NOT NULL, head TEXT NOT NULL,
 publications BIGINT NOT NULL, legacy_boundary BOOLEAN NOT NULL);
";

/// The first column of every table.
pub(crate) fn scope_key(scope: &Scope) -> serde_json::Result<String> {
    serde_json::to_string(scope)
}

/// Starts the transaction of a writer and creates what is missing.
///
/// One transaction covers DDL, publication and retention. Shared database writers serialize to
/// prevent concurrent initialization and stale retention decisions. The catalog is read under their
/// lock, so whatever another writer has just created counts.
pub(crate) async fn begin(pool: &PgPool) -> Result<Transaction<'static, Postgres>, Error> {
    let mut tx = pool.begin().await.map_err(|_| Error::Database)?;
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    let complete: bool = sqlx::query_scalar(COMPLETE)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    if !complete {
        sqlx::raw_sql(TABLES)
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Database)?;
    }
    Ok(tx)
}
/// Creates the table of the migration receipts, which only a migration needs.
pub(crate) async fn create_migrations(tx: &mut Transaction<'_, Postgres>) -> Result<(), Error> {
    sqlx::raw_sql(MIGRATIONS)
        .execute(&mut **tx)
        .await
        .map_err(|_| Error::Database)?;
    Ok(())
}
