//! Tunnel assignment is serialized so an address can never have two owners.
use crate::{PeerConnector, TrackerFetch, stream_connect::StreamConnector};
use librqbit_core::hash_id::Id20;
use parking_lot::Mutex;
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TunnelId(pub u32);
#[derive(Clone)]
pub struct TunnelSpec {
    pub peer_id: Id20,
    pub connector: Arc<dyn PeerConnector>,
    pub tracker_fetch: Option<TrackerFetch>,
}
pub struct TunnelStats {
    pub id: TunnelId,
    pub live_peers: u32,
    pub connecting_peers: u32,
    pub fetched_bytes: u64,
    pub age: Duration,
    pub first_byte_after: Option<Duration>,
}
pub(crate) struct Tunnel {
    pub id: TunnelId,
    pub peer_id: Id20,
    pub connector: Arc<StreamConnector>,
    pub fetch: Option<TrackerFetch>,
    pub cancel: CancellationToken,
    created: Instant,
    counters: Mutex<Counters>,
}
#[derive(Default)]
struct Counters {
    live: u32,
    connecting: u32,
    bytes: u64,
    first: Option<Duration>,
}
struct Table {
    next: u64,
    tunnels: BTreeMap<TunnelId, Arc<Tunnel>>,
    owners: HashMap<SocketAddr, TunnelId>,
}
#[derive(Clone)]
pub(crate) struct TunnelPool {
    table: Arc<Mutex<Table>>,
    cap: Option<usize>,
    pub changed: Arc<tokio::sync::Notify>,
}
impl TunnelPool {
    pub fn new(cap: Option<usize>) -> Self {
        Self {
            table: Arc::new(Mutex::new(Table {
                next: 0,
                tunnels: BTreeMap::new(),
                owners: HashMap::new(),
            })),
            cap,
            changed: Default::default(),
        }
    }
    pub fn add(&self, spec: TunnelSpec) -> anyhow::Result<TunnelId> {
        self.add_connector(
            spec.peer_id,
            Arc::new(StreamConnector::custom(spec.connector)),
            spec.tracker_fetch,
        )
    }
    pub fn add_connector(
        &self,
        peer_id: Id20,
        connector: Arc<StreamConnector>,
        fetch: Option<TrackerFetch>,
    ) -> anyhow::Result<TunnelId> {
        let mut t = self.table.lock();
        let id = TunnelId(
            t.next
                .try_into()
                .map_err(|_| anyhow::anyhow!("tunnel ids exhausted"))?,
        );
        t.next += 1;
        t.tunnels.insert(
            id,
            Arc::new(Tunnel {
                id,
                peer_id,
                connector,
                fetch,
                cancel: CancellationToken::new(),
                created: Instant::now(),
                counters: Default::default(),
            }),
        );
        drop(t);
        self.changed.notify_waiters();
        Ok(id)
    }
    pub fn remove(&self, id: TunnelId) -> anyhow::Result<()> {
        let mut t = self.table.lock();
        let tunnel = t
            .tunnels
            .remove(&id)
            .ok_or_else(|| anyhow::anyhow!("unknown tunnel"))?;
        tunnel.cancel.cancel();
        t.owners.retain(|_, owner| *owner != id);
        drop(t);
        self.changed.notify_waiters();
        Ok(())
    }
    pub fn entries(&self) -> Vec<Arc<Tunnel>> {
        self.table.lock().tunnels.values().cloned().collect()
    }
    pub fn assigned(&self, addr: SocketAddr) -> bool {
        self.table.lock().owners.contains_key(&addr)
    }
    pub fn assign(&self, addr: SocketAddr) -> Option<TunnelLease> {
        let mut t = self.table.lock();
        if t.owners.contains_key(&addr) {
            return None;
        }
        let tunnel = t
            .tunnels
            .values()
            .filter_map(|t| {
                let c = t.counters.lock();
                let n = c.live as usize + c.connecting as usize;
                if self.cap.is_some_and(|cap| n >= cap) {
                    None
                } else {
                    Some((n, t.clone()))
                }
            })
            .min_by_key(|(n, t)| (*n, t.id))?
            .1;
        tunnel.counters.lock().connecting += 1;
        t.owners.insert(addr, tunnel.id);
        Some(TunnelLease {
            pool: self.clone(),
            addr,
            tunnel,
            live: false,
        })
    }
    /// How many tunnels have at least one live peer.
    pub fn live_count(&self) -> usize {
        self.table
            .lock()
            .tunnels
            .values()
            .filter(|t| t.counters.lock().live > 0)
            .count()
    }
    pub fn stats(&self) -> Vec<TunnelStats> {
        self.entries()
            .into_iter()
            .map(|t| {
                let c = t.counters.lock();
                TunnelStats {
                    id: t.id,
                    live_peers: c.live,
                    connecting_peers: c.connecting,
                    fetched_bytes: c.bytes,
                    age: t.created.elapsed(),
                    first_byte_after: c.first,
                }
            })
            .collect()
    }
}
pub(crate) struct TunnelLease {
    pool: TunnelPool,
    addr: SocketAddr,
    pub tunnel: Arc<Tunnel>,
    live: bool,
}
impl std::ops::Deref for TunnelLease {
    type Target = Tunnel;
    fn deref(&self) -> &Tunnel {
        &self.tunnel
    }
}
impl TunnelLease {
    pub fn connected(&mut self) {
        if !self.live {
            let mut c = self.tunnel.counters.lock();
            c.connecting -= 1;
            c.live += 1;
            self.live = true;
        }
    }
}
impl Tunnel {
    pub fn received(&self, bytes: u64) {
        let mut c = self.counters.lock();
        c.bytes = c.bytes.saturating_add(bytes);
        if bytes > 0 && c.first.is_none() {
            c.first = Some(self.created.elapsed());
        }
    }
}
impl Drop for TunnelLease {
    fn drop(&mut self) {
        let mut t = self.pool.table.lock();
        if t.owners.get(&self.addr) == Some(&self.id) {
            t.owners.remove(&self.addr);
        }
        let mut c = self.tunnel.counters.lock();
        if self.live {
            c.live -= 1;
        } else {
            c.connecting -= 1;
        }
        drop(c);
        drop(t);
        self.pool.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn table(cap: Option<usize>) -> TunnelPool {
        TunnelPool::new(cap)
    }
    fn spec() -> TunnelSpec {
        TunnelSpec {
            peer_id: Id20::new([0; 20]),
            connector: Arc::new(Never),
            tracker_fetch: None,
        }
    }
    struct Never;
    impl PeerConnector for Never {
        fn connect(
            &self,
            _: SocketAddr,
        ) -> futures::future::BoxFuture<'static, std::io::Result<crate::BoxPeerStream>> {
            Box::pin(futures::future::pending())
        }
    }
    fn addr(n: u16) -> SocketAddr {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    #[test]
    fn a_new_address_goes_to_the_tunnel_with_the_fewest_peers() {
        let t = table(None);
        let a = t.add(spec()).unwrap();
        let b = t.add(spec()).unwrap();
        let c = t.add(spec()).unwrap();
        let x = t.assign(addr(1)).unwrap();
        let y = t.assign(addr(2)).unwrap();
        let z = t.assign(addr(3)).unwrap();
        let w = t.assign(addr(4)).unwrap();
        drop(y);
        assert_eq!(t.assign(addr(5)).unwrap().id, b);
        assert_eq!((x.id, z.id, w.id), (a, c, a));
    }
    #[test]
    fn an_address_is_never_held_by_two_tunnels() {
        let t = table(None);
        t.add(spec()).unwrap();
        let _a = t.assign(addr(1)).unwrap();
        assert!(t.assign(addr(1)).is_none());
    }
    #[test]
    fn a_full_tunnel_is_skipped() {
        let t = table(Some(2));
        let a = t.add(spec()).unwrap();
        let b = t.add(spec()).unwrap();
        let x = t.assign(addr(1)).unwrap();
        let y = t.assign(addr(2)).unwrap();
        let z = t.assign(addr(3)).unwrap();
        assert_eq!(t.assign(addr(4)).unwrap().id, b);
        let w = t.assign(addr(4)).unwrap();
        assert_eq!(w.id, b);
        assert!(t.assign(addr(5)).is_none());
        assert_eq!((x.id, y.id, z.id), (a, b, a));
    }
    #[test]
    fn removing_a_tunnel_frees_its_addresses() {
        let t = table(None);
        let a = t.add(spec()).unwrap();
        let b = t.add(spec()).unwrap();
        let x = t.assign(addr(1)).unwrap();
        t.remove(a).unwrap();
        assert!(x.cancel.is_cancelled());
        let y = t.assign(addr(1)).unwrap();
        assert_eq!(y.id, b);
        drop(x);
        assert!(t.assign(addr(1)).is_none());
    }
    #[test]
    fn tunnel_ids_are_not_reused() {
        let t = table(None);
        let a = t.add(spec()).unwrap();
        t.remove(a).unwrap();
        assert_ne!(a, t.add(spec()).unwrap());
    }
}
