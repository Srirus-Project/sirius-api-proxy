//! What may stand in a request, an identity or a path of the ledger.

/// A version, hash, environment or profile: one component that is safe in a path.
pub(crate) fn component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}
/// A UUID in its hyphenated lower-case form, as IDs are written into paths and the ledger.
pub(crate) fn canonical_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.to_string() == value)
}
