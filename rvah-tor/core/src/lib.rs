//! The rvah-tor core: a torrent engine whose every connection goes through Tor.
//!
//! Nothing in this crate opens a network connection except through the Tor
//! client in [`tor`]; names are never resolved locally.

pub mod adapt;
pub mod api;
pub mod cache;
pub mod cache_duty;
pub mod dir_sink;
pub mod engine;
mod peer_book;
pub mod pick;
pub mod pool;
pub mod reader;
pub mod retry;
pub mod tor;
pub mod tor_http;
pub mod trackers;
pub mod transport_tor;
pub mod window;

pub use api::{
    CircuitStatus, DeadReason, PrepareError, PrepareRequest, Stage, State, StreamId, StreamStatus,
};
pub use engine::{Engine, Transport};
pub use pick::pick_file;
pub use reader::Reader;
pub use tor::{Group, Tor, TorConnector, TorStatus};
pub use tor_http::{HttpTarget, http_target, tor_http_get};
pub use transport_tor::TorTransport;

/// The crate version, as reported to the app and the command line.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_not_empty() {
        assert!(!crate::version().is_empty());
    }
}
