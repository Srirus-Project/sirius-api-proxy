//! Bounded reads of the mirror.

use crate::{
    history::{history_entry, HistoryRow},
    schema, Config, Error, HistoryPage,
};
use sirius_core::{
    digest::{digest, hash_valid},
    names::safe_component,
    scope::Scope,
};
use sirius_master::{
    json_shape::validate_json,
    published::{Document, PublishedManifest},
};
use sqlx::{
    postgres::{PgConnectOptions, PgPoolOptions},
    PgPool, Row,
};
use std::time::Duration;

/// Waiting for a pooled/new read connection fails fast; the read deadline still bounds the whole read.
const READ_ACQUIRE_LIMIT: Duration = Duration::from_secs(5);
/// Shared bounded read pool. Construction performs no network I/O.
#[derive(Clone)]
pub struct Reader {
    pool: std::sync::Arc<tokio::sync::OnceCell<PgPool>>,
    options: PgConnectOptions,
    timeout: Duration,
    acquire: Duration,
    connections: u32,
}
impl Reader {
    pub fn new(config: &Config) -> Result<Self, Error> {
        let timeout = config.read_timeout();
        Ok(Self {
            pool: Default::default(),
            options: config.read_options()?,
            timeout,
            acquire: timeout.min(READ_ACQUIRE_LIMIT),
            connections: config.max_read_connections,
        })
    }
    /// Read deadline, pool acquire limit and server options (no credentials). No network I/O.
    #[cfg(test)]
    pub(crate) async fn limits(&self) -> (Duration, Duration, Option<String>) {
        (
            self.timeout,
            self.pool().await.options().get_acquire_timeout(),
            self.options.get_options().map(str::to_owned),
        )
    }
    async fn pool(&self) -> &PgPool {
        self.pool
            .get_or_init(|| async {
                PgPoolOptions::new()
                    .max_connections(self.connections)
                    .acquire_timeout(self.acquire)
                    .connect_lazy_with(self.options.clone())
            })
            .await
    }
    pub async fn document(
        &self,
        scope: &Scope,
        hash: Option<&str>,
        table: Option<&str>,
    ) -> Result<Document, Error> {
        if !scope.region.master_supported()
            || hash.is_some_and(|h| !hash_valid(h))
            || table.is_some_and(|t| hash.is_none() || !safe_component(t))
        {
            return Err(Error::InvalidRequest);
        }
        tokio::time::timeout(self.timeout, self.document_inner(scope, hash, table))
            .await
            .map_err(|_| Error::Timeout)?
    }
    async fn document_inner(
        &self,
        scope: &Scope,
        hash: Option<&str>,
        table: Option<&str>,
    ) -> Result<Document, Error> {
        let key = schema::scope_key(scope).map_err(|_| Error::Config)?;
        let mut tx = self
            .pool()
            .await
            .begin()
            .await
            .map_err(|_| Error::Database)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Database)?;
        // Bound bytes on the database side, before decoding/allocating a response.
        let row = sqlx::query("SELECT content_hash, CASE WHEN octet_length(manifest)<=1048576 THEN manifest END AS manifest FROM public.sirius_master_snapshots WHERE scope=$1 AND content_hash=COALESCE($2,(SELECT content_hash FROM public.sirius_master_current WHERE scope=$1))")
            .bind(&key).bind(hash).fetch_optional(&mut *tx).await.map_err(|_| Error::Database)?.ok_or(Error::NotFound)?;
        let selected: String = row.try_get("content_hash").map_err(|_| Error::Database)?;
        let manifest_bytes: Option<Vec<u8>> =
            row.try_get("manifest").map_err(|_| Error::Database)?;
        let manifest_bytes = manifest_bytes.ok_or(Error::Integrity)?;
        let manifest: PublishedManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| Error::Integrity)?;
        manifest.validate(scope).map_err(|_| Error::Integrity)?;
        if manifest.content_sha256 != selected || hash.is_some_and(|h| h != selected) {
            return Err(Error::Integrity);
        }
        let bytes = if let Some(table) = table {
            let name = format!("{table}.json");
            let expected = manifest
                .files
                .iter()
                .find(|f| f.name == name)
                .ok_or(Error::NotFound)?;
            let row = sqlx::query("SELECT sha256, CASE WHEN octet_length(bytes)<=67108864 THEN bytes END AS bytes FROM public.sirius_master_documents WHERE scope=$1 AND content_hash=$2 AND name=$3")
                .bind(&key).bind(&selected).bind(name).fetch_optional(&mut *tx).await.map_err(|_| Error::Database)?.ok_or(Error::Integrity)?;
            let stored: String = row.try_get("sha256").map_err(|_| Error::Database)?;
            let data: Option<Vec<u8>> = row.try_get("bytes").map_err(|_| Error::Database)?;
            let data = data.ok_or(Error::Integrity)?;
            if data.len() as u64 != expected.size
                || stored != expected.sha256
                || digest(&data) != expected.sha256
            {
                return Err(Error::Integrity);
            }
            validate_json(&data).map_err(|_| Error::Integrity)?;
            data
        } else {
            manifest_bytes
        };
        tx.commit().await.map_err(|_| Error::Database)?;
        Ok(Document {
            etag: format!("\"{}\"", digest(&bytes)),
            version: manifest.version,
            bytes,
        })
    }
    pub async fn history(
        &self,
        scope: &Scope,
        limit: usize,
        before: Option<i64>,
    ) -> Result<HistoryPage, Error> {
        if !scope.region.master_supported()
            || !(1..=200).contains(&limit)
            || before.is_some_and(|n| n <= 0)
        {
            return Err(Error::InvalidRequest);
        }
        tokio::time::timeout(self.timeout, self.history_inner(scope, limit, before))
            .await
            .map_err(|_| Error::Timeout)?
    }
    async fn history_inner(
        &self,
        scope: &Scope,
        limit: usize,
        before: Option<i64>,
    ) -> Result<HistoryPage, Error> {
        let key = schema::scope_key(scope).map_err(|_| Error::Config)?;
        // Metadata columns are read through to_jsonb, so a table not yet upgraded from 1.2
        // reads them as null. Oversized text is cut one byte past the version bound, so it is
        // still rejected rather than silently truncated; the time is rendered in UTC.
        let rows = sqlx::query("SELECT h.id,h.content_hash,EXISTS(SELECT 1 FROM public.sirius_master_snapshots s WHERE s.scope=h.scope AND s.content_hash=h.content_hash) AS retained,to_char(h.published_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS published_at,substr(to_jsonb(h)->>'version',1,257) AS version,substr(to_jsonb(h)->>'resource_version',1,257) AS resource_version,(to_jsonb(h)->>'file_count')::bigint AS file_count,(to_jsonb(h)->>'total_size')::bigint AS total_size FROM public.sirius_master_history h WHERE h.scope=$1 AND ($2::bigint IS NULL OR h.id<$2) ORDER BY h.id DESC LIMIT $3")
            .bind(key).bind(before).bind((limit + 1) as i64).fetch_all(self.pool().await).await.map_err(|_| Error::Database)?;
        let more = rows.len() > limit;
        let mut entries = Vec::new();
        for row in rows.into_iter().take(limit) {
            let get = |_: sqlx::Error| Error::Database;
            entries.push(history_entry(HistoryRow {
                id: row.try_get("id").map_err(get)?,
                content_hash: row.try_get("content_hash").map_err(get)?,
                retained: row.try_get("retained").map_err(get)?,
                published_at: row.try_get("published_at").map_err(get)?,
                version: row.try_get("version").map_err(get)?,
                resource_version: row.try_get("resource_version").map_err(get)?,
                file_count: row.try_get("file_count").map_err(get)?,
                total_size: row.try_get("total_size").map_err(get)?,
            })?);
        }
        let next_before = if more {
            entries.last().map(|e| e.sequence.clone())
        } else {
            None
        };
        Ok(HistoryPage {
            entries,
            next_before,
        })
    }
}
