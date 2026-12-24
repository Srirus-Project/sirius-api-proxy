//! What a publication or an adoption can fail with. No variant carries arguments, paths or URLs.
use sirius_core::problems::ConfigProblems;

/// The two refusals whose text starts with their name need a decision by an operator; the manual
/// and scripts look for that name.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid or unowned Master Git repository")]
    Ownership,
    #[error("invalid Master Git commit policy")]
    CommitConfig,
    /// The path of each problem is the setting inside the section of the remote.
    #[error("invalid Master Git remote configuration:{}", .0.under_heading())]
    RemoteConfig(#[from] ConfigProblems),
    #[error("RemoteChanged: Master Git remote history is incompatible or could not be verified")]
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
    #[error("NotAdoptable: Master Git remote branch is absent or has no recognizable publication for this scope and layout")]
    NotAdoptable,
    #[error("invalid Master Git time budget")]
    TimeoutConfig,
}
