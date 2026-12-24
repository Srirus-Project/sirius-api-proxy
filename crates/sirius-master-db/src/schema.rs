//! The tables of the mirror.
//!
//! Other releases read and write the same tables, also at the same time. The text of the
//! statements and the key of a scope must therefore stay as they are.

use sirius_core::scope::Scope;

// 1.3.0 added nullable per-event metadata to history (no backfill). Tables created by 1.2.x
// are upgraded once: ALTER TABLE takes an exclusive lock even when every column exists, so it
// only runs while a column is missing and steady-state publication never blocks history reads.
pub(crate) const TABLES: &str = "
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
/// One row for each scope that was filled from the file history.
pub(crate) const MIGRATIONS: &str = "
CREATE TABLE IF NOT EXISTS public.sirius_master_migrations (
 scope TEXT PRIMARY KEY, source_hash TEXT NOT NULL, head TEXT NOT NULL,
 publications BIGINT NOT NULL, legacy_boundary BOOLEAN NOT NULL);
";

/// The first column of every table.
pub(crate) fn scope_key(scope: &Scope) -> serde_json::Result<String> {
    serde_json::to_string(scope)
}
