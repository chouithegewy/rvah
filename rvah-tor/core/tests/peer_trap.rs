//! A trap peer: an address the transport refuses to reach, as Tor refuses to
//! reach this machine's own addresses. Whatever arrives at the trap went
//! around the transport, which is how a peer would be reached outside Tor.
//!
//! The trap is named in every way the engine learns of peers and trackers
//! from outside: as an extra peer, as an HTTP tracker and as a UDP tracker.
mod support;

use futures::{FutureExt, future::BoxFuture};
use librqbit::{BoxPeerStream, PeerConnector, TunnelSpec};
use rvah_tor::{Engine, State, Transport};
use std::{
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

const MIB: u64 = 1 << 20;

/// The swarm's loopback transport, except that the trap is recorded and
/// refused.
struct Guarded {
    inner: Arc<dyn Transport>,
    trap: SocketAddr,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
}
struct GuardedConnector {
    inner: Arc<dyn PeerConnector>,
    trap: SocketAddr,
    asked: Arc<Mutex<Vec<SocketAddr>>>,
}
impl PeerConnector for GuardedConnector {
    fn connect(&self, addr: SocketAddr) -> BoxFuture<'static, io::Result<BoxPeerStream>> {
        self.asked.lock().unwrap().push(addr);
        if addr == self.trap {
            return async { Err(io::Error::other("the transport does not reach the trap")) }
                .boxed();
        }
        self.inner.connect(addr)
    }
}
impl Transport for Guarded {
    fn new_tunnel(&self) -> TunnelSpec {
        let mut spec = self.inner.new_tunnel();
        spec.connector = Arc::new(GuardedConnector {
            inner: spec.connector,
            trap: self.trap,
            asked: self.asked.clone(),
        });
        spec
    }
    fn swap_group(&self) {
        self.inner.swap_group();
    }
    fn ready(&self) -> (bool, u8) {
        self.inner.ready()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_trap_peer_is_tried_through_the_transport_and_never_directly() {
    let swarm = support::Swarm::new(16 * MIB).await;
    let trap_tcp = support::SilentPeer::start().await;
    let trap = trap_tcp.addr();
    let trap_udp = std::net::UdpSocket::bind(trap).unwrap();
    trap_udp.set_nonblocking(true).unwrap();

    let asked = Arc::new(Mutex::new(Vec::new()));
    let transport = Arc::new(Guarded {
        inner: swarm.transport(),
        trap,
        asked: asked.clone(),
    });
    let engine = Engine::new(transport, swarm.tmp("cache"), Some(256 * MIB))
        .await
        .unwrap();
    engine.set_extra_peers(vec![trap]);
    let mut request = swarm.request();
    request.trackers.push(format!("http://{trap}/announce"));
    request.trackers.push(format!("udp://{trap}/announce"));

    let id = engine.prepare(request).await.unwrap();
    let status = support::wait_for(
        &engine,
        &id,
        |s| s.state != State::Starting,
        Duration::from_secs(30),
    )
    .await;
    assert_eq!(status.state, State::Ready);

    // The stream really plays, through the transport.
    let mut reader = engine.open(&id, 0).await.unwrap();
    let mut read = vec![0u8; (4 * MIB) as usize];
    let mut filled = 0;
    while filled < read.len() {
        let n = reader.read(&mut read[filled..]).await.unwrap();
        assert!(n > 0, "the file ended early");
        filled += n;
    }
    assert_eq!(read, swarm.bytes(0, 0..4 * MIB));

    // The engine did try the trap, and it asked the transport to.
    assert!(
        asked.lock().unwrap().contains(&trap),
        "the engine never tried the trap peer"
    );
    let dialled = engine.dialled_peers();
    assert!(dialled.contains(&trap));
    assert!(dialled.contains(&swarm.seeder_addr()));

    // Nothing reached the trap: no connection, no datagram.
    assert_eq!(
        trap_tcp.accepted(),
        0,
        "a connection reached the trap around the transport"
    );
    let mut buffer = [0u8; 64];
    let datagram = trap_udp.recv_from(&mut buffer);
    assert!(
        matches!(&datagram, Err(e) if e.kind() == io::ErrorKind::WouldBlock),
        "a datagram reached the trap around the transport"
    );

    // And the trap works: one direct connection is seen.
    let _direct = tokio::net::TcpStream::connect(trap).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(trap_tcp.accepted(), 1);
}
