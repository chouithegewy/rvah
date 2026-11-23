//! Live tests: they need the network and a working Tor bootstrap, so they are
//! ignored by default. Run them with `cargo test -p rvah-tor -- --ignored`.

use std::time::{Duration, Instant};

use rvah_tor::{Tor, tor_http_get};

/// Starts Tor in a fresh directory and waits (up to two minutes) for it to be
/// ready for traffic.
async fn ready_tor() -> (tempfile::TempDir, std::sync::Arc<Tor>) {
    let dir = tempfile::tempdir().unwrap();
    let tor = Tor::start(&dir.path().join("state"), &dir.path().join("cache"))
        .await
        .unwrap();
    let began = Instant::now();
    let mut last = 101;
    while !tor.status().ready {
        let status = tor.status();
        if status.progress != last {
            last = status.progress;
            eprintln!("tor bootstrap {}%", status.progress);
        }
        assert!(
            began.elapsed() < Duration::from_secs(120),
            "tor did not become ready: {:?}",
            status.blocked
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("tor ready after {:?}", began.elapsed());
    (dir, tor)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the network"]
async fn live_get_through_tor_reports_tor() {
    let (_dir, tor) = ready_tor().await;
    let url = "https://check.torproject.org/api/ip".parse().unwrap();
    let body = tor_http_get(&tor, &url, &tor.new_group(), Duration::from_secs(60))
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("\"IsTor\":true"), "{body}");
}

/// The site answers every plain-HTTP request with a redirect to HTTPS, so this
/// covers `connect_host` and plain HTTP over Tor, and that a redirect is an
/// error rather than something followed.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the network"]
async fn live_plain_http_redirect_is_reported_not_followed() {
    let (_dir, tor) = ready_tor().await;
    let url = "http://check.torproject.org/api/ip".parse().unwrap();
    let err = tor_http_get(&tor, &url, &tor.new_group(), Duration::from_secs(60))
        .await
        .unwrap_err();
    let err = err.to_string();
    assert!(err.contains("redirect") && err.contains("301"), "{err}");
}
