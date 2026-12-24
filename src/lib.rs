//! The API proxy for BanG Dream! Our Notes. The program calls [`cli`]; below it are `assembly`, which
//! builds the services, `adapters`, which join the workers to the game, and `config`, which reads what
//! an operator wrote.
//!
//! This package only puts the crates of the workspace together. What a service does is in `crates/`.

pub mod cli;

mod adapters;
mod assembly;
mod config;
