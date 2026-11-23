//! The rvah-tor core: a torrent engine whose every connection goes through Tor.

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
