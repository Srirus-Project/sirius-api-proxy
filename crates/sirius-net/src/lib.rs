//! Outbound rules for every service that is not the game: proxy addresses, download limits and
//! retries, CDN authorization, origins, service tokens and the one HTTP client constructor.

pub mod authorization;
pub mod client;
pub mod download;
pub mod origin;
pub mod proxy;
pub mod response;
pub mod token;
