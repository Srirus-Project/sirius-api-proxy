//! Upper bounds of what is read, decoded and accepted.

/// `MasterManifest.json` of a source.
pub const MAX_MANIFEST: u64 = 1024 * 1024;
/// One encrypted table.
pub(crate) const MAX_ENCRYPTED: u64 = 32 * 1024 * 1024;
/// One decoded table.
pub(crate) const MAX_JSON: u64 = 64 * 1024 * 1024;
/// All tables of a snapshot together, encrypted or decoded.
pub const MAX_TOTAL: u64 = 512 * 1024 * 1024;
/// `tables.json` of a snapshot.
pub(crate) const MAX_INDEX: u64 = 1024 * 1024;
