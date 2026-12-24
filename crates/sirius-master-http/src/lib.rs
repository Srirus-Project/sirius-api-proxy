//! The HTTP form of Master documents, shared by the API and the registry: conditional requests,
//! bundles, table responses that hold their read permit and the mapping of store errors.

pub mod admission_body;
pub mod bundle;

#[cfg(test)]
mod tests;
