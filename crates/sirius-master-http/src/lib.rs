//! The HTTP form of Master documents, shared by the API and the registry: documents with entity
//! tags, bundles, pages of the history, answers that hold their read permit, and what the failures
//! of the stores mean for a client.
//!
//! The two services differ in details that their consumers rely on. Those are parameters here or
//! stay in the handlers, never a question of which service is running.

pub mod admission_body;
pub mod bundle;
mod conditional;
pub mod document;
pub mod errors;
pub mod query;
pub mod store;

#[cfg(test)]
mod tests;
