//! What a publication or an adoption can fail with. No variant carries arguments, paths or URLs.

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid or unowned Master Git repository")]
    Ownership,
    #[error("invalid Master Git commit policy")]
    CommitConfig,
    #[error("invalid Master Git remote configuration")]
    RemoteConfig,
    #[error("Master Git remote history is incompatible or could not be verified")]
    RemoteChanged,
    #[error("Master Git repository is already owned")]
    Locked,
    #[error("Master Git snapshot verification or storage failed")]
    Snapshot,
    #[error("Master Git publication failed")]
    Git,
    #[error("invalid Master Git layout or branch")]
    LayoutConfig,
    #[error("Master snapshot has no recorded asset version")]
    AssetVersion,
    #[error("Master Git remote branch is absent or has no recognizable publication for this scope and layout")]
    NotAdoptable,
    #[error("invalid Master Git time budget")]
    TimeoutConfig,
}
