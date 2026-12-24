//! Master documents: those that are installed on this node and those that are published to the
//! database. The paths of the first kind say nothing about it, those of the second have `database`.
mod bundle;
mod database;
mod files;

use crate::state::{MasterDatabase, MasterFiles};
use axum::Router;
use std::sync::Arc;

pub(crate) fn routes(files: &Arc<MasterFiles>, database: &Arc<MasterDatabase>) -> Router {
    files::routes(files.clone())
        .merge(bundle::routes(files.clone()))
        .merge(database::routes(database.clone()))
}
