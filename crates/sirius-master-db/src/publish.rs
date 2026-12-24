//! Publication: content, event, current pointer and retention in one transaction.

use crate::{schema, snapshot::Snapshot, Config, Error};
use serde::{Deserialize, Serialize};
use sirius_core::scope::Scope;
use sirius_master::published::PublishedManifest;
use sqlx::{postgres::PgPoolOptions, PgPool, Postgres, Row, Transaction};
use std::{path::Path, time::Duration};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub content_sha256: String,
    pub tables: usize,
    pub bytes: u64,
    pub changed: bool,
}
/// Verify local CURRENT without loading database credentials or establishing a connection.
pub async fn verify_current(source: &Path, scope: Scope) -> Result<Receipt, Error> {
    let source = source.to_owned();
    tokio::task::spawn_blocking(move || {
        let snapshot = Snapshot::verified(&source, scope, None)?;
        Ok(Receipt {
            tables: snapshot.tables.len(),
            bytes: snapshot.bytes(),
            content_sha256: snapshot.manifest.content_sha256,
            changed: false,
        })
    })
    .await
    .map_err(|_| Error::Snapshot)?
}
/// Verify the entire pinned local snapshot before any database connection or mutation.
/// Cancellation rolls back the transaction; an uncertain commit is reconciled by content identity.
pub async fn publish(config: &Config, source: &Path, scope: Scope) -> Result<Receipt, Error> {
    config.validate()?;
    let source = source.to_owned();
    let snapshot = tokio::task::spawn_blocking(move || Snapshot::verified(&source, scope, None))
        .await
        .map_err(|_| Error::Snapshot)??;
    let options = config.options()?;
    let duration = Duration::from_secs(config.timeout_seconds);
    tokio::time::timeout(duration, async {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(duration)
            .connect_with(options)
            .await
            .map_err(|_| Error::Database)?;
        let result = publish_snapshot(&pool, config.keep_snapshots, snapshot).await;
        pool.close().await;
        result
    })
    .await
    .map_err(|_| Error::Timeout)?
}

async fn publish_snapshot(
    pool: &PgPool,
    keep: usize,
    snapshot: Snapshot,
) -> Result<Receipt, Error> {
    let mut tx = pool.begin().await.map_err(|_| Error::Database)?;
    // One transaction covers DDL, publication and retention. Shared database writers
    // serialize to prevent concurrent initialization and stale retention decisions.
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    sqlx::raw_sql(schema::TABLES)
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    let receipt = store_snapshot(&mut tx, keep, snapshot, None).await?;
    tx.commit().await.map_err(|_| Error::Database)?;
    Ok(receipt)
}

/// Writes the content unless the same content is there, the event, the current pointer and the
/// retention. A migration passes the time of the publication if the file history has one, and
/// records an event even when the content does not change.
pub(crate) async fn store_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    keep: usize,
    snapshot: Snapshot,
    publication: Option<Option<String>>,
) -> Result<Receipt, Error> {
    let scope = schema::scope_key(&snapshot.manifest.scope).map_err(|_| Error::Snapshot)?;
    let hash = &snapshot.manifest.content_sha256;
    let current: Option<String> =
        sqlx::query_scalar("SELECT content_hash FROM public.sirius_master_current WHERE scope=$1")
            .bind(&scope)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|_| Error::Database)?;
    let existing: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT manifest FROM public.sirius_master_snapshots WHERE scope=$1 AND content_hash=$2",
    )
    .bind(&scope)
    .bind(hash)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|_| Error::Database)?;
    if let Some(bytes) = existing {
        let saved: PublishedManifest =
            serde_json::from_slice(&bytes).map_err(|_| Error::Integrity)?;
        saved
            .validate(&snapshot.manifest.scope)
            .map_err(|_| Error::Integrity)?;
        if saved.content_sha256 != *hash {
            return Err(Error::Integrity);
        }
        let rows = sqlx::query("SELECT name,sha256,bytes,document FROM public.sirius_master_documents WHERE scope=$1 AND content_hash=$2 ORDER BY name")
            .bind(&scope).bind(hash).fetch_all(&mut **tx).await.map_err(|_| Error::Database)?;
        if rows.len() != snapshot.tables.len() {
            return Err(Error::Integrity);
        }
        for (row, (file, bytes, value)) in rows.iter().zip(&snapshot.tables) {
            let name: String = row.try_get("name").map_err(|_| Error::Database)?;
            let sha: String = row.try_get("sha256").map_err(|_| Error::Database)?;
            let stored: Vec<u8> = row.try_get("bytes").map_err(|_| Error::Database)?;
            let json: serde_json::Value = row.try_get("document").map_err(|_| Error::Database)?;
            if name != file.name || sha != file.sha256 || &stored != bytes || &json != value {
                return Err(Error::Integrity);
            }
        }
        // Asset-version provenance is outside content identity: identical tables may gain a
        // recorded asset version. Keep the served manifest current without losing a known one.
        if snapshot.manifest.resource_version.is_some()
            && saved.resource_version != snapshot.manifest.resource_version
        {
            sqlx::query("UPDATE public.sirius_master_snapshots SET manifest=$3 WHERE scope=$1 AND content_hash=$2")
                .bind(&scope).bind(hash).bind(&snapshot.manifest_bytes).execute(&mut **tx).await.map_err(|_| Error::Database)?;
        }
    } else {
        sqlx::query("INSERT INTO public.sirius_master_snapshots(scope,content_hash,manifest,touched) VALUES($1,$2,$3,0)")
            .bind(&scope).bind(hash).bind(&snapshot.manifest_bytes).execute(&mut **tx).await.map_err(|_| Error::Database)?;
        for (file, bytes, value) in &snapshot.tables {
            sqlx::query("INSERT INTO public.sirius_master_documents(scope,content_hash,name,sha256,bytes,document) VALUES($1,$2,$3,$4,$5,$6)")
                .bind(&scope).bind(hash).bind(&file.name).bind(&file.sha256).bind(bytes).bind(value)
                .execute(&mut **tx).await.map_err(|_| Error::Database)?;
        }
    }
    let bytes = snapshot.bytes();
    let changed = publication.is_some() || current.as_ref() != Some(hash);
    if changed {
        // Events are immutable: each records the provenance known when it was written.
        let total = i64::try_from(bytes).map_err(|_| Error::Snapshot)?;
        let sequence: i64 = sqlx::query_scalar("INSERT INTO public.sirius_master_history(scope,content_hash,published_at,version,resource_version,file_count,total_size) VALUES($1,$2,COALESCE($3::text::timestamptz,CURRENT_TIMESTAMP),$4,$5,$6,$7) RETURNING id")
            .bind(&scope).bind(hash).bind(publication.flatten()).bind(&snapshot.manifest.version)
            .bind(snapshot.manifest.resource_version.as_deref()).bind(snapshot.tables.len() as i64).bind(total)
            .fetch_one(&mut **tx).await.map_err(|_| Error::Database)?;
        sqlx::query("UPDATE public.sirius_master_snapshots SET touched=$3 WHERE scope=$1 AND content_hash=$2")
            .bind(&scope).bind(hash).bind(sequence).execute(&mut **tx).await.map_err(|_| Error::Database)?;
        sqlx::query("INSERT INTO public.sirius_master_current(scope,content_hash) VALUES($1,$2) ON CONFLICT(scope) DO UPDATE SET content_hash=EXCLUDED.content_hash")
            .bind(&scope).bind(hash).execute(&mut **tx).await.map_err(|_| Error::Database)?;
    }
    sqlx::query("DELETE FROM public.sirius_master_snapshots WHERE scope=$1 AND content_hash<>$2 AND content_hash NOT IN (SELECT content_hash FROM public.sirius_master_snapshots WHERE scope=$1 ORDER BY touched DESC,content_hash LIMIT $3)")
        .bind(&scope).bind(hash).bind(keep as i64).execute(&mut **tx).await.map_err(|_| Error::Database)?;
    Ok(Receipt {
        content_sha256: hash.clone(),
        tables: snapshot.tables.len(),
        bytes,
        changed,
    })
}
