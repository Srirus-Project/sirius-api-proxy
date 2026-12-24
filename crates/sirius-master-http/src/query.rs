//! The query of the routes that list the history.
use serde::Deserialize;
use sirius_core::error::AppError;

/// `C` is what a page can start behind: the name of a snapshot on disk, a number in the database.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryQuery<C> {
    pub before: Option<C>,
    #[serde(default = "default_limit")]
    limit: usize,
}
fn default_limit() -> usize {
    20
}
impl<C> HistoryQuery<C> {
    /// How many entries are asked for, at least one and at most `longest`.
    pub fn limit(&self, longest: usize) -> Result<usize, AppError> {
        if (1..=longest).contains(&self.limit) {
            Ok(self.limit)
        } else {
            Err(AppError::InvalidRequest)
        }
    }
}
