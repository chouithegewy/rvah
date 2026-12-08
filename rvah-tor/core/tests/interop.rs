//! The encrypted handshake against other clients, on loopback.
//!
//! These need `transmission-cli` and `aria2c` on the path and are run by
//! hand: `cargo test -p rvah-tor --test interop -- --ignored`. Each client
//! seeds the harness's film from its own copy of the torrent file, set to
//! require encryption, and the engine fetches from it and from nobody else.

mod support;

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use rvah_tor::{Engine, State};

const FILM: u64 = 8 << 20;

/// A port nothing listens on right now.
fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Where a client's own output goes: a file under `RVAH_INTEROP_LOG` when
/// that names a folder (to see why a handshake failed), nowhere otherwise.
fn output(name: &str) -> Stdio {
    match std::env::var_os("RVAH_INTEROP_LOG") {
        Some(dir) => std::fs::File::create(std::path::Path::new(&dir).join(name))
            .map(Stdio::from)
            .unwrap_or_else(|_| Stdio::null()),
        None => Stdio::null(),
    }
}

/// Keeps a copy of what a client was given, beside its output.
fn keep(name: &str, bytes: &[u8]) {
    if let Some(dir) = std::env::var_os("RVAH_INTEROP_LOG") {
        let _ = std::fs::write(std::path::Path::new(&dir).join(name), bytes);
    }
}

/// How much a client says: everything when its output is kept.
fn verbose() -> bool {
    std::env::var_os("RVAH_INTEROP_LOG").is_some()
}

/// Ends the client when the test does, however it ends.
struct Client(Child);

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Fetches the film from the one peer at `addr` and checks what arrived.
async fn fetch_encrypted_from(swarm: &support::Swarm, addr: SocketAddr) {
    let transport = support::LoopbackTransport::naming(vec![addr]);
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(64 << 20))
        .await
        .unwrap();
    let id = engine.prepare(swarm.request()).await.unwrap();
    let st = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(60),
    )
    .await;
    assert_eq!(st.state, State::Ready, "{st:?}");
    assert!(st.dial_encrypted >= 1, "{st:?}");
    assert_eq!(st.dial_answers, st.dial_encrypted, "{st:?}");
    let on_disk = swarm.tmp("cache").join(&id.0).join("film.mkv");
    let mut start = std::fs::read(on_disk).unwrap();
    start.truncate(1 << 20);
    assert_eq!(start, swarm.bytes(0, 0..1 << 20));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs transmission-cli and RVAH_INTEROP_DIR; run by hand"]
async fn transmission_that_requires_encryption_serves_the_film() {
    // Where the client may read and write. A distribution can confine it to
    // a few folders of the person's (its own cache, the downloads folder):
    // name one of those, and this makes and removes its own folder in it.
    let Some(base) = std::env::var_os("RVAH_INTEROP_DIR") else {
        panic!("set RVAH_INTEROP_DIR to a folder transmission-cli may use");
    };
    let own = tempfile::tempdir_in(base).unwrap();
    let swarm = support::Swarm::new(FILM).await;
    let port = free_port();
    let (config, content) = (own.path().join("config"), own.path().join("content"));
    std::fs::create_dir_all(&config).unwrap();
    std::fs::create_dir_all(&content).unwrap();
    std::fs::copy(swarm.content_dir().join("film.mkv"), content.join("film.mkv")).unwrap();
    let torrent = own.path().join("film.torrent");
    std::fs::write(&torrent, swarm.torrent()).unwrap();
    // Nothing leaves this machine: no DHT, no local discovery, no µTP, no
    // port mapping, and it listens on loopback only.
    std::fs::write(
        config.join("settings.json"),
        format!(
            r#"{{"bind-address-ipv4":"127.0.0.1","bind-address-ipv6":"::1","dht-enabled":false,
            "lpd-enabled":false,"utp-enabled":false,"pex-enabled":false,"port-forwarding-enabled":false,
            "encryption":2,"peer-port":{port},"peer-port-random-on-start":false,
            "download-dir":"{}","message-level":{}}}"#,
            content.display(),
            if verbose() { 6 } else { 1 },
        ),
    )
    .unwrap();
    let client = Client(
        Command::new("transmission-cli")
            .args(["--config-dir", config.to_str().unwrap()])
            .args(["--download-dir", content.to_str().unwrap()])
            .args(["--port", &port.to_string()])
            .args(["--encryption-required", "--no-portmap"])
            .arg(torrent.to_str().unwrap())
            .stdin(Stdio::null())
            .stdout(output("transmission.out"))
            .stderr(output("transmission.err"))
            .spawn()
            .expect("transmission-cli starts"),
    );
    // It checks the file it was given before it has anything to give; the
    // engine's dials until then are answered by a peer that holds no piece.
    fetch_encrypted_from(&swarm, (Ipv4Addr::LOCALHOST, port).into()).await;
    drop(client);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs aria2c; run by hand"]
async fn aria2_that_requires_encryption_serves_the_film() {
    let swarm = support::Swarm::new(FILM).await;
    let port = free_port();
    let torrent = swarm.tmp("film.torrent");
    std::fs::create_dir_all(torrent.parent().unwrap()).unwrap();
    std::fs::write(&torrent, swarm.torrent()).unwrap();
    keep("film.torrent", swarm.torrent());
    let client = Client(
        Command::new("aria2c")
            .args(["--dir", swarm.content_dir().to_str().unwrap()])
            .args(["--listen-port", &port.to_string()])
            .arg("--interface=127.0.0.1")
            .arg("--bt-require-crypto=true")
            .arg("--bt-force-encryption=true")
            .arg("--bt-min-crypto-level=arc4")
            .arg("--bt-seed-unverified=true")
            .arg("--seed-ratio=0.0")
            .arg("--enable-dht=false")
            .arg("--enable-dht6=false")
            .arg("--bt-enable-lpd=false")
            .arg("--enable-peer-exchange=false")
            .arg("--bt-tracker-connect-timeout=1")
            .arg(if verbose() { "--console-log-level=debug" } else { "--quiet=true" })
            .arg(torrent.to_str().unwrap())
            .stdin(Stdio::null())
            .stdout(output("aria2.out"))
            .stderr(output("aria2.err"))
            .spawn()
            .expect("aria2c starts"),
    );
    fetch_encrypted_from(&swarm, (Ipv4Addr::LOCALHOST, port).into()).await;
    drop(client);
}
