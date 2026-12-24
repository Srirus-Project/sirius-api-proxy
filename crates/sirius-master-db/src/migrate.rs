//! The one-time migration of the committed file history into an empty scope.

use crate::{publish::store_snapshot, schema, snapshot::Snapshot, Config, Error};
use serde::{Deserialize, Serialize};
use sirius_core::{digest::digest, scope::Scope};
use sirius_master::history::{committed_history, History};
use sqlx::{postgres::PgPoolOptions, PgPool, Row};
use std::{path::Path, time::Duration};

/// The recorded migration. `changed` is false when an earlier run with the same plan wrote it.
#[derive(Debug, Serialize, Deserialize)]
pub struct MigrationReceipt {
    pub head: String,
    pub source_sha256: String,
    pub publications: usize,
    pub legacy_boundary: bool,
    /// The plan ended at the file retention boundary: only the retained window was
    /// migrated. Absent means false. The plan digest already covers it, so no column.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retention_boundary: bool,
    pub changed: bool,
}
/// One-time migration of committed file publications into an empty database scope.
pub async fn migrate_history(
    config: &Config,
    source: &Path,
    scope: Scope,
) -> Result<MigrationReceipt, Error> {
    config.validate()?;
    let root = source.to_owned();
    let expected_scope = scope.clone();
    // Verify each source payload before opening a connection, retaining one snapshot
    // at a time. CURRENT is read once; subsequent installations cannot change the plan.
    let history = tokio::task::spawn_blocking(move || {
        let history =
            committed_history(&root, expected_scope.clone()).map_err(|_| Error::Snapshot)?;
        for entry in &history.entries {
            let snapshot =
                Snapshot::verified(&root, expected_scope.clone(), Some(&entry.snapshot))?;
            if snapshot.manifest.content_sha256 != entry.content_sha256 {
                return Err(Error::Snapshot);
            }
        }
        Ok::<_, Error>(history)
    })
    .await
    .map_err(|_| Error::Snapshot)??;
    let source_sha256 = migration_plan_digest(&history)?;
    let options = config.options()?;
    let duration = Duration::from_secs(config.timeout_seconds);
    tokio::time::timeout(duration, async {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(duration)
            .connect_with(options)
            .await
            .map_err(|_| Error::Database)?;
        let result =
            migrate_transaction(&pool, config.keep_snapshots, source, history, source_sha256).await;
        pool.close().await;
        result
    })
    .await
    .map_err(|_| Error::Timeout)?
}

/// Hash of a migration source plan, stored as the durable receipt in
/// `sirius_master_migrations.source_hash` and compared on every replay. This is a frozen format:
/// exactly the 1.2 serialization of [`History`]. It must not follow History's public
/// shape (1.3.0 added `resource_version` to entries), or replaying `master-db-migrate` on a scope
/// migrated by an earlier release would be refused as an integrity conflict. The 1.3.0
/// `retention_boundary` is omitted when false, so plans of never-pruned directories keep
/// their 1.2 digest.
pub fn migration_plan_digest(history: &History) -> Result<String, Error> {
    #[derive(Serialize)]
    struct PlanV1<'a> {
        schema_version: u32,
        scope: &'a Scope,
        head: &'a str,
        entries: Vec<PlanEntryV1<'a>>,
        has_more: bool,
        next_before: Option<&'a str>,
        legacy_boundary: bool,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        retention_boundary: bool,
    }
    #[derive(Serialize)]
    struct PlanEntryV1<'a> {
        snapshot: &'a str,
        version: &'a str,
        content_sha256: &'a str,
        published_at: Option<chrono::DateTime<chrono::Utc>>,
        file_count: usize,
        total_size: u64,
    }
    let plan = PlanV1 {
        schema_version: history.schema_version,
        scope: &history.scope,
        head: &history.head,
        entries: history
            .entries
            .iter()
            .map(|e| PlanEntryV1 {
                snapshot: &e.snapshot,
                version: &e.version,
                content_sha256: &e.content_sha256,
                published_at: e.published_at,
                file_count: e.file_count,
                total_size: e.total_size,
            })
            .collect(),
        has_more: history.has_more,
        next_before: history.next_before.as_deref(),
        legacy_boundary: history.legacy_boundary,
        retention_boundary: history.retention_boundary,
    };
    Ok(digest(
        &serde_json::to_vec(&plan).map_err(|_| Error::Snapshot)?,
    ))
}

/// Publication time as sent to PostgreSQL. TIMESTAMPTZ holds microseconds and rounds a finer
/// value, which could move an event to the next microsecond, so the rest is cut off here.
fn publication_time(time: chrono::DateTime<chrono::Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

async fn migrate_transaction(
    pool: &PgPool,
    keep: usize,
    source: &Path,
    history: History,
    source_sha256: String,
) -> Result<MigrationReceipt, Error> {
    let mut tx = pool.begin().await.map_err(|_| Error::Database)?;
    sqlx::query("SELECT pg_advisory_xact_lock(7369726975731200)")
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    sqlx::raw_sql(schema::TABLES)
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    sqlx::raw_sql(schema::MIGRATIONS)
        .execute(&mut *tx)
        .await
        .map_err(|_| Error::Database)?;
    let scope = schema::scope_key(&history.scope).map_err(|_| Error::Snapshot)?;
    let saved = sqlx::query("SELECT source_hash,head,publications,legacy_boundary FROM public.sirius_master_migrations WHERE scope=$1")
        .bind(&scope).fetch_optional(&mut *tx).await.map_err(|_| Error::Database)?;
    let mut receipt = MigrationReceipt {
        head: history.head.clone(),
        source_sha256,
        publications: history.entries.len(),
        legacy_boundary: history.legacy_boundary,
        retention_boundary: history.retention_boundary,
        changed: false,
    };
    if let Some(row) = saved {
        if row
            .try_get::<String, _>("source_hash")
            .map_err(|_| Error::Database)?
            != receipt.source_sha256
            || row
                .try_get::<String, _>("head")
                .map_err(|_| Error::Database)?
                != receipt.head
            || row
                .try_get::<i64, _>("publications")
                .map_err(|_| Error::Database)?
                != receipt.publications as i64
            || row
                .try_get::<bool, _>("legacy_boundary")
                .map_err(|_| Error::Database)?
                != receipt.legacy_boundary
        {
            return Err(Error::Integrity);
        }
        // A durable receipt acknowledges the original migration even after later
        // publications or retention. Retrying must never rewind the current pointer.
        tx.commit().await.map_err(|_| Error::Database)?;
        return Ok(receipt);
    }
    let occupied: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM public.sirius_master_snapshots WHERE scope=$1 UNION ALL SELECT 1 FROM public.sirius_master_current WHERE scope=$1 UNION ALL SELECT 1 FROM public.sirius_master_history WHERE scope=$1)")
        .bind(&scope).fetch_one(&mut *tx).await.map_err(|_| Error::Database)?;
    if occupied {
        return Err(Error::Integrity);
    }
    for entry in history.entries.into_iter().rev() {
        let root = source.to_owned();
        let scope = history.scope.clone();
        let id = entry.snapshot;
        let snapshot =
            tokio::task::spawn_blocking(move || Snapshot::verified(&root, scope, Some(&id)))
                .await
                .map_err(|_| Error::Snapshot)??;
        if snapshot.manifest.content_sha256 != entry.content_sha256 {
            return Err(Error::Snapshot);
        }
        store_snapshot(
            &mut tx,
            keep,
            snapshot,
            Some(entry.published_at.map(publication_time)),
        )
        .await?;
    }
    sqlx::query("INSERT INTO public.sirius_master_migrations(scope,source_hash,head,publications,legacy_boundary) VALUES($1,$2,$3,$4,$5)")
        .bind(&scope).bind(&receipt.source_sha256).bind(&receipt.head).bind(receipt.publications as i64)
        .bind(receipt.legacy_boundary).execute(&mut *tx).await.map_err(|_| Error::Database)?;
    tx.commit().await.map_err(|_| Error::Database)?;
    receipt.changed = true;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrated_publication_time_is_cut_to_microseconds() {
        for (time, sent) in [
            // PostgreSQL would round the first two up, the second one into the next second.
            (
                "2026-10-01T08:30:00.123456999Z",
                "2026-10-01T08:30:00.123456Z",
            ),
            (
                "2026-12-31T23:59:59.999999999Z",
                "2026-12-31T23:59:59.999999Z",
            ),
            (
                "2026-10-01T08:30:00.123456001Z",
                "2026-10-01T08:30:00.123456Z",
            ),
            ("2026-10-01T08:30:00Z", "2026-10-01T08:30:00.000000Z"),
        ] {
            let time: chrono::DateTime<chrono::Utc> = time.parse().unwrap();
            assert_eq!(publication_time(time), sent);
            let stored: chrono::DateTime<chrono::Utc> = sent.parse().unwrap();
            assert_eq!(stored.timestamp_micros(), time.timestamp_micros());
        }
    }
}
