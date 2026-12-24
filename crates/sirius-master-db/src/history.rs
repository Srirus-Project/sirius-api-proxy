//! Publication events as the database keeps them and as a reader answers them.

use crate::Error;
use serde::Serialize;
use sirius_core::{digest::hash_valid, names::safe_version};
use sirius_master::limits::MAX_TOTAL;

#[derive(Serialize)]
pub struct HistoryEntry {
    pub sequence: String,
    pub content_sha256: String,
    pub retained: bool,
    pub published_at: chrono::DateTime<chrono::Utc>,
    /// Event metadata, null on events written before 1.3.0 or by a 1.2.x writer (no backfill).
    /// With a version, a null `resource_version` means no asset version was recorded.
    pub version: Option<String>,
    pub resource_version: Option<String>,
    pub file_count: Option<u64>,
    pub total_size: Option<u64>,
}
/// One history row as read from the database, before validation.
pub(crate) struct HistoryRow {
    pub id: i64,
    pub content_hash: String,
    pub retained: bool,
    pub published_at: Option<String>,
    pub version: Option<String>,
    pub resource_version: Option<String>,
    pub file_count: Option<i64>,
    pub total_size: Option<i64>,
}
/// Validate a stored event. Invalid rows fail closed without echoing any stored value.
pub(crate) fn history_entry(row: HistoryRow) -> Result<HistoryEntry, Error> {
    let published_at = row
        .published_at
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .ok_or(Error::Integrity)?
        .with_timezone(&chrono::Utc);
    let (file_count, total_size) = match (&row.version, row.file_count, row.total_size) {
        (None, None, None) => (None, None),
        (Some(_), Some(count), Some(total))
            if count >= 1 && count <= total && total as u64 <= MAX_TOTAL =>
        {
            (Some(count as u64), Some(total as u64))
        }
        _ => return Err(Error::Integrity),
    };
    if row.id <= 0
        || !hash_valid(&row.content_hash)
        || (row.resource_version.is_some() && row.version.is_none())
        || [&row.version, &row.resource_version]
            .into_iter()
            .flatten()
            .any(|v| !safe_version(v))
    {
        return Err(Error::Integrity);
    }
    Ok(HistoryEntry {
        sequence: row.id.to_string(),
        content_sha256: row.content_hash,
        retained: row.retained,
        published_at,
        version: row.version,
        resource_version: row.resource_version,
        file_count,
        total_size,
    })
}
#[derive(Serialize)]
pub struct HistoryPage {
    pub entries: Vec<HistoryEntry>,
    pub next_before: Option<String>,
}
