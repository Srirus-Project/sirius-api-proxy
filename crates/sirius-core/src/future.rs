//! The return type of ports.
use std::{future::Future, pin::Pin};

/// What an asynchronous method of a port returns: a trait object cannot have `async` methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
