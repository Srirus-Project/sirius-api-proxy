//! What reading, importing or publishing can fail with. No variant carries contents or paths.

#[derive(Debug, thiserror::Error)]
pub enum MasterError {
    #[error("another Master writer is active")]
    Busy,
    #[error("Master table not found")]
    NotFound,
    #[error("Master file I/O failed")]
    Io(#[from] std::io::Error),
    #[error("invalid Master manifest or JSON")]
    Format,
    #[error("Master size limit exceeded")]
    Limit,
    #[error("Master encrypted file hash or size mismatch")]
    Integrity,
    #[error("Master decryption failed")]
    Cipher,
    #[error("Master key and IV must each be 64 hex characters")]
    Key,
}
