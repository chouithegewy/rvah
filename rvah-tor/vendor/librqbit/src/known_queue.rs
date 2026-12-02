//! Addresses known to answer: closed only because there was no room for
//! them, or let go as slower than the peers kept. They are dialled again
//! before addresses never tried, those turned away first.
use crate::torrent_state::live::peer::Release;
use std::{collections::VecDeque, net::SocketAddr};

#[derive(Default)]
pub(crate) struct KnownQueue {
    inner: parking_lot::Mutex<Inner>,
    /// Woken (one permit kept) when an address is pushed.
    pub notify: tokio::sync::Notify,
}
#[derive(Default)]
struct Inner {
    turned_away: VecDeque<SocketAddr>,
    let_go: VecDeque<SocketAddr>,
}
impl Inner {
    fn tier(&mut self, why: Release) -> &mut VecDeque<SocketAddr> {
        match why {
            Release::TurnedAway => &mut self.turned_away,
            Release::LetGo => &mut self.let_go,
        }
    }
}
impl KnownQueue {
    pub fn push(&self, addr: SocketAddr, why: Release) {
        self.inner.lock().tier(why).push_back(addr);
        self.notify.notify_one();
    }
    /// Puts back an address that was popped and could not be placed, where
    /// it was.
    pub fn push_front(&self, addr: SocketAddr, why: Release) {
        self.inner.lock().tier(why).push_front(addr);
    }
    /// The next address: every one turned away before any let go, each in
    /// the order it came.
    pub fn pop(&self) -> Option<(SocketAddr, Release)> {
        let mut inner = self.inner.lock();
        if let Some(addr) = inner.turned_away.pop_front() {
            return Some((addr, Release::TurnedAway));
        }
        inner.let_go.pop_front().map(|addr| (addr, Release::LetGo))
    }
    pub fn is_empty(&self) -> bool {
        let inner = self.inner.lock();
        inner.turned_away.is_empty() && inner.let_go.is_empty()
    }
    /// Drops every address of a host that is no longer to be dialled.
    pub fn remove_ip(&self, ip: std::net::IpAddr) {
        let mut inner = self.inner.lock();
        inner.turned_away.retain(|addr| addr.ip() != ip);
        inner.let_go.retain(|addr| addr.ip() != ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn addr(n: u16) -> SocketAddr {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    #[test]
    fn turned_away_comes_before_let_go_and_each_is_first_in_first_out() {
        let q = KnownQueue::default();
        q.push(addr(1), Release::LetGo);
        q.push(addr(2), Release::TurnedAway);
        q.push(addr(3), Release::LetGo);
        q.push(addr(4), Release::TurnedAway);
        let order: Vec<_> = std::iter::from_fn(|| q.pop()).map(|(a, _)| a.port()).collect();
        assert_eq!(order, [2, 4, 1, 3]);
        assert!(q.is_empty());
    }
    #[test]
    fn a_banned_host_leaves_the_queue_with_all_its_addresses() {
        let q = KnownQueue::default();
        let other: SocketAddr = (std::net::Ipv4Addr::new(127, 0, 0, 2), 5).into();
        q.push(addr(1), Release::TurnedAway);
        q.push(other, Release::TurnedAway);
        q.push(addr(2), Release::LetGo);
        q.remove_ip(addr(1).ip());
        assert_eq!(q.pop().map(|(a, _)| a), Some(other));
        assert!(q.is_empty());
    }
    #[test]
    fn an_address_put_back_keeps_its_place() {
        let q = KnownQueue::default();
        q.push(addr(1), Release::TurnedAway);
        q.push(addr(2), Release::TurnedAway);
        let (first, why) = q.pop().unwrap();
        q.push_front(first, why);
        assert_eq!(q.pop().unwrap().0, addr(1));
    }
}
