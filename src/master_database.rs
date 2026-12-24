//! The old path of the PostgreSQL mirror, until its last user names `sirius-master-db` itself.
#[cfg(test)]
pub(crate) use sirius_master_db::migration_plan_digest;
pub use sirius_master_db::{
    migrate_history, publish, verify_current, Config, Error, HistoryEntry, HistoryPage, Import,
    MigrationReceipt, Reader, Receipt,
};
