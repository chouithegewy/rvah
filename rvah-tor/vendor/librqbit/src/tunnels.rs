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
    /// Of those, the peers that have answered: their handshake came back
    /// through the tunnel.
    pub answered_peers: u32,
    pub connecting_peers: u32,
    /// Addresses known to answer, being dialled again in places kept for them.
    pub known_peers: u32,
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
    /// Live peers whose handshake came back through the tunnel.
    answered: u32,
    connecting: u32,
    /// Addresses known to answer being dialled again: each holds a place.
    known: u32,
    bytes: u64,
    first: Option<Duration>,
}
struct Table {
    next: u64,
    tunnels: BTreeMap<TunnelId, Arc<Tunnel>>,
    owners: HashMap<SocketAddr, TunnelId>,
    /// The most peers a tunnel takes from now on, in place of the pool's cap.
    share: Option<usize>,
    /// The most live peers over all the tunnels.
    stream: Option<usize>,
}
impl Table {
    /// Live peers, and places held for addresses known to answer, over all
    /// the tunnels.
    fn totals(&self) -> (usize, usize) {
        self.tunnels.values().fold((0, 0), |(live, known), t| {
            let c = t.counters.lock();
            (live + c.live as usize, known + c.known as usize)
        })
    }
    /// Whether the stream may take one more peer.
    fn stream_has_room(&self) -> bool {
        let (live, known) = self.totals();
        self.stream.is_none_or(|cap| live + known < cap)
    }
}
#[derive(Clone)]
pub(crate) struct TunnelPool {
    table: Arc<Mutex<Table>>,
    /// The most peers a tunnel holds.
    cap: Option<usize>,
    /// The most addresses a tunnel tries at a time. Without it, an address
    /// being tried takes one of the tunnel's places for peers.
    attempts: Option<usize>,
    pub changed: Arc<tokio::sync::Notify>,
}
impl TunnelPool {
    pub fn new(cap: Option<usize>, attempts: Option<usize>) -> Self {
        Self {
            table: Arc::new(Mutex::new(Table {
                next: 0,
                tunnels: BTreeMap::new(),
                owners: HashMap::new(),
                share: None,
                stream: None,
            })),
            cap,
            attempts,
            changed: Default::default(),
        }
    }
    /// The most peers a tunnel takes now.
    fn cap_now(&self, t: &Table) -> Option<usize> {
        t.share.or(self.cap)
    }
    /// Whether a tunnel with these counts may try one more address never
    /// tried. A place held for an address known to answer is not free.
    fn has_room(&self, c: &Counters, cap: Option<usize>) -> bool {
        let (live, connecting, known) = (c.live as usize, c.connecting as usize, c.known as usize);
        match self.attempts {
            // Most addresses a tracker names never answer: a tunnel tries
            // many at a time, and stops when it holds the peers it may.
            Some(attempts) => cap.is_none_or(|cap| live + known < cap) && connecting < attempts,
            None => cap.is_none_or(|cap| live + connecting + known < cap),
        }
    }
    /// After the stream is ready: a tunnel takes at most `share` new peers
    /// (`None`: the pool's cap again), and the stream at most `stream` live
    /// peers over all the tunnels (`None`: no such cap). Peers already live
    /// stay.
    pub fn set_limits(&self, share: Option<usize>, stream: Option<usize>) {
        {
            let mut t = self.table.lock();
            t.share = share;
            t.stream = stream;
        }
        self.changed.notify_waiters();
    }
    /// The most peers a tunnel takes now, and the most live peers the stream
    /// may hold over all the tunnels.
    pub fn limits(&self) -> (Option<usize>, Option<usize>) {
        let t = self.table.lock();
        (self.cap_now(&t), t.stream)
    }
    /// The tunnel an address is held by.
    pub fn owner(&self, addr: SocketAddr) -> Option<TunnelId> {
        self.table.lock().owners.get(&addr).copied()
    }
    /// The stream has a cap and holds all the live peers it allows.
    pub fn full(&self) -> bool {
        let t = self.table.lock();
        t.stream.is_some_and(|cap| t.totals().0 >= cap)
    }
    /// A tunnel for an address known to answer, in a free place held for it
    /// until it answers: a tunnel qualifies while its live peers and such
    /// places are fewer than it may hold, and the stream's likewise.
    pub fn assign_known(&self, addr: SocketAddr) -> Option<TunnelLease> {
        let mut t = self.table.lock();
        if t.owners.contains_key(&addr) || !t.stream_has_room() {
            return None;
        }
        let cap = self.cap_now(&t);
        let tunnel = t
            .tunnels
            .values()
            .filter_map(|t| {
                let c = t.counters.lock();
                let held = c.live as usize + c.known as usize;
                let n = held + c.connecting as usize;
                cap.is_none_or(|cap| held < cap).then(|| (n, t.clone()))
            })
            .min_by_key(|(n, t)| (*n, t.id))?
            .1;
        tunnel.counters.lock().known += 1;
        t.owners.insert(addr, tunnel.id);
        Some(TunnelLease {
            pool: self.clone(),
            addr,
            tunnel,
            live: false,
            answered: false,
            known: true,
        })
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
        if t.owners.contains_key(&addr) || !t.stream_has_room() {
            return None;
        }
        let cap = self.cap_now(&t);
        let tunnel = t
            .tunnels
            .values()
            .filter_map(|t| {
                let c = t.counters.lock();
                let n = c.live as usize + c.connecting as usize + c.known as usize;
                self.has_room(&c, cap).then(|| (n, t.clone()))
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
            answered: false,
            known: false,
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
    /// How many tunnels carry no peer and hold no place for one that is
    /// being dialled again: a peer moved now would find them free.
    pub fn without_peers(&self) -> usize {
        self.table
            .lock()
            .tunnels
            .values()
            .filter(|t| {
                let c = t.counters.lock();
                c.live == 0 && c.known == 0
            })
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
                    answered_peers: c.answered,
                    connecting_peers: c.connecting,
                    known_peers: c.known,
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
    /// Its handshake came back.
    answered: bool,
    /// The address is known to answer and holds a place until it does.
    known: bool,
}
impl std::ops::Deref for TunnelLease {
    type Target = Tunnel;
    fn deref(&self) -> &Tunnel {
        &self.tunnel
    }
}
impl TunnelLease {
    /// The address answered. `false` when its tunnel, or the stream, already
    /// holds the peers it may: the connection is one too many and is to be
    /// closed.
    #[must_use]
    pub fn connected(&mut self) -> bool {
        if self.live {
            return true;
        }
        let full = {
            let t = self.pool.table.lock();
            let (live_total, _) = t.totals();
            let cap = self.pool.cap_now(&t);
            let mut c = self.tunnel.counters.lock();
            // A place held for this answer is its own: it does not count
            // against it.
            let full = cap.is_some_and(|cap| c.live as usize >= cap)
                || t.stream.is_some_and(|cap| live_total >= cap);
            if !full {
                if self.known {
                    c.known -= 1;
                } else {
                    c.connecting -= 1;
                }
                c.live += 1;
                self.live = true;
            }
            full
        };
        // A tunnel that has just filled up tries no more addresses, and one
        // that turned a connection away has not changed: nobody is woken.
        !full
    }
}
impl TunnelLease {
    /// The peer's handshake came back through the tunnel: it carries a
    /// peer now, not just an open connection.
    pub fn answered(&mut self) {
        if self.live && !self.answered {
            self.answered = true;
            self.tunnel.counters.lock().answered += 1;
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
        if self.answered {
            c.answered -= 1;
        }
        if self.live {
            c.live -= 1;
        } else if self.known {
            c.known -= 1;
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
        TunnelPool::new(cap, None)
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
    fn a_tunnel_carries_a_peer_once_one_has_answered_through_it() {
        // A connection that opens through a tunnel and never carries
        // anything is no peer: the tunnel's path is dead, and it is one the
        // pool must still be able to replace.
        let pool = table(Some(6));
        pool.add(spec()).unwrap();
        let mut lease = pool.assign(addr(1)).unwrap();
        assert!(lease.connected());
        assert_eq!((pool.stats()[0].live_peers, pool.stats()[0].answered_peers), (1, 0));
        lease.answered();
        lease.answered();
        assert_eq!(pool.stats()[0].answered_peers, 1, "counted once");
        drop(lease);
        assert_eq!((pool.stats()[0].live_peers, pool.stats()[0].answered_peers), (0, 0));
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
    fn a_tunnel_tries_more_addresses_than_it_may_hold_peers() {
        // Most addresses a tracker names never answer. If each of them
        // took one of a tunnel's few places while it was being tried, the
        // few that do answer would wait behind them for many seconds.
        let t = TunnelPool::new(Some(2), Some(5));
        let a = t.add(spec()).unwrap();
        let leases: Vec<_> = (1..=5).map(|n| t.assign(addr(n)).unwrap()).collect();
        assert!(leases.iter().all(|l| l.id == a));
        // Five are being tried: no sixth.
        assert!(t.assign(addr(6)).is_none());
        drop(leases);
        assert!(t.assign(addr(6)).is_some());
    }
    #[test]
    fn a_connection_made_when_its_tunnel_is_full_is_turned_away() {
        let t = TunnelPool::new(Some(2), Some(5));
        t.add(spec()).unwrap();
        let mut leases: Vec<_> = (1..=3).map(|n| t.assign(addr(n)).unwrap()).collect();
        assert!(leases[0].connected());
        assert!(leases[1].connected());
        // The third answers too, and the tunnel holds its two peers.
        assert!(!leases[2].connected());
        let stats = &t.stats()[0];
        assert_eq!((stats.live_peers, stats.connecting_peers), (2, 1));
        // A tunnel that holds all the peers it may tries no more addresses.
        assert!(t.assign(addr(4)).is_none());
        // One of its peers goes: there is room again, for an address that
        // is tried now or for one that answers late.
        leases.remove(0);
        assert!(leases[1].connected());
        assert!(t.assign(addr(4)).is_none());
        leases.remove(0);
        assert!(t.assign(addr(4)).is_some());
    }
    #[test]
    fn attempts_are_spread_over_the_tunnels() {
        let t = TunnelPool::new(Some(1), Some(3));
        let a = t.add(spec()).unwrap();
        let b = t.add(spec()).unwrap();
        let leases: Vec<_> = (1..=6).map(|n| t.assign(addr(n)).unwrap()).collect();
        let on_a = leases.iter().filter(|l| l.id == a).count();
        let on_b = leases.iter().filter(|l| l.id == b).count();
        assert_eq!((on_a, on_b), (3, 3));
        assert!(t.assign(addr(7)).is_none());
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
    fn a_known_address_takes_a_free_place_and_no_more() {
        let t = TunnelPool::new(Some(2), Some(5));
        t.add(spec()).unwrap();
        let mut live = t.assign(addr(1)).unwrap();
        assert!(live.connected());
        // One place is free: one address known to answer takes it.
        let known = t.assign_known(addr(2));
        assert!(known.is_some());
        assert!(t.assign_known(addr(3)).is_none());
        assert_eq!(t.stats()[0].known_peers, 1);
    }
    #[test]
    fn the_stream_cap_turns_away_an_answer_when_full() {
        let t = TunnelPool::new(Some(6), Some(32));
        let a = t.add(spec()).unwrap();
        let b = t.add(spec()).unwrap();
        t.set_limits(None, Some(1));
        let mut x = t.assign(addr(1)).unwrap();
        let mut y = t.assign(addr(2)).unwrap();
        assert_eq!((x.id, y.id), (a, b));
        assert!(x.connected());
        // The stream holds the one peer it may: the second answer is one too many.
        assert!(!y.connected());
        assert!(t.assign(addr(3)).is_none());
        assert!(t.full());
        assert_eq!(t.stats().iter().map(|s| s.live_peers).sum::<u32>(), 1);
    }
    #[test]
    fn a_smaller_share_limits_new_peers_only() {
        let t = TunnelPool::new(Some(6), Some(32));
        let a = t.add(spec()).unwrap();
        let mut on_a: Vec<_> = (1..=3).map(|n| t.assign(addr(n)).unwrap()).collect();
        assert!(on_a.iter_mut().all(|l| l.connected()));
        let b = t.add(spec()).unwrap();
        t.set_limits(Some(1), None);
        // The three on a stay; a takes no one new.
        let held = |id| t.stats().iter().find(|s| s.id == id).unwrap().live_peers;
        assert_eq!(held(a), 3);
        let mut next = t.assign(addr(4)).unwrap();
        assert_eq!(next.id, b);
        assert!(next.connected());
        assert!(t.assign(addr(5)).is_none());
        assert_eq!(t.owner(addr(4)), Some(b));
        assert_eq!(t.owner(addr(1)), Some(a));
        assert!(!t.full());
    }
    #[test]
    fn known_leases_count_against_the_stream_cap() {
        let t = TunnelPool::new(Some(6), Some(32));
        t.add(spec()).unwrap();
        t.set_limits(None, Some(2));
        let mut live = t.assign(addr(1)).unwrap();
        assert!(live.connected());
        let mut known = t.assign_known(addr(2)).unwrap();
        assert!(t.assign_known(addr(3)).is_none());
        // Nor does an untried address get the place the known one holds.
        assert!(t.assign(addr(4)).is_none());
        assert!(known.connected());
        assert!(t.full());
    }
    #[test]
    fn tunnel_ids_are_not_reused() {
        let t = table(None);
        let a = t.add(spec()).unwrap();
        t.remove(a).unwrap();
        assert_ne!(a, t.add(spec()).unwrap());
    }
}
