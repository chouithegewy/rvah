//! Linux kernel-descriptor checks: a failed transport must never fall back
//! to direct sockets. The negative control injects a real UDP socket.
#![cfg(target_os = "linux")]

use futures::{FutureExt, future::BoxFuture};
use librqbit::{BoxPeerStream, PeerConnector, TrackerFetch};
use rvah_tor::{Engine, PrepareRequest, Transport};
use std::{collections::HashSet, io, net::SocketAddr, sync::Arc, time::Duration};

struct Refuse;
impl PeerConnector for Refuse {
    fn connect(&self, _addr: SocketAddr) -> BoxFuture<'static, io::Result<BoxPeerStream>> {
        async { Err(io::Error::other("test transport refuses every peer")) }.boxed()
    }
}
impl Transport for Refuse {
    fn connector(&self) -> Arc<dyn PeerConnector> {
        Arc::new(Refuse)
    }
    fn tracker_fetch(&self) -> TrackerFetch {
        Arc::new(|_| async { anyhow::bail!("test transport refuses trackers") }.boxed())
    }
    fn swap_group(&self) {}
    fn ready(&self) -> (bool, u8) {
        (true, 100)
    }
}
fn sockets() -> HashSet<String> {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .flatten()
        .filter_map(|f| std::fs::read_link(f.path()).ok())
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| p.starts_with("socket:"))
        .collect()
}
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_transport_never_opens_a_socket() {
    let dir = tempfile::tempdir().unwrap();
    let before = sockets();
    // The negative-control child imitates the engine's former unconditional
    // UDP tracker bind, including when every advertised tracker is HTTP.
    let _leak = std::env::var_os("RVAH_TEST_UDP_LEAK")
        .map(|_| std::net::UdpSocket::bind("127.0.0.1:0").unwrap());
    let engine = Engine::new(Arc::new(Refuse), dir.path().join("cache"), None)
        .await
        .unwrap();
    let mut hash = [0u8; 20];
    getrandom::fill(&mut hash).unwrap();
    let id = engine
        .prepare(PrepareRequest {
            info_hash: hash.iter().map(|b| format!("{b:02x}")).collect(),
            name: String::new(),
            season: None,
            episode: None,
            runtime_s: None,
            trackers: vec![
                "udp://tracker.invalid:6969/announce".into(),
                "http://tracker.invalid/announce".into(),
            ],
        })
        .await
        .unwrap();
    let mut unexpected = HashSet::new();
    for _ in 0..100 {
        unexpected.extend(sockets().difference(&before).cloned());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    engine.stop(&id);
    assert!(
        unexpected.is_empty(),
        "unexpected socket descriptors: {unexpected:?}"
    );
}
#[test]
fn the_socket_detector_rejects_a_real_udp_bypass() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_refused_transport_never_opens_a_socket",
            "--nocapture",
        ])
        .env("RVAH_TEST_UDP_LEAK", "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "the injected UDP bypass escaped detection"
    );
    assert!(
        log.contains("unexpected socket descriptors")
            || err.contains("unexpected socket descriptors"),
        "child failed for another reason: {log} {err}"
    );
}
#[test]
fn production_core_has_no_direct_socket_api() {
    // Recursively scan only production source; #[cfg(test)] modules may use
    // loopback networking for the HTTP-over-Tor parser tests.
    fn scan(path: &std::path::Path) {
        for entry in std::fs::read_dir(path).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                scan(&path);
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            let production = source.split("#[cfg(test)]").next().unwrap();
            for forbidden in [
                "tokio::net",
                "std::net::TcpStream",
                "UdpSocket",
                "lookup_host",
                "ToSocketAddrs",
            ] {
                assert!(
                    !production.contains(forbidden),
                    "direct networking API {forbidden} in {}",
                    path.display()
                );
            }
        }
    }
    scan(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
}
