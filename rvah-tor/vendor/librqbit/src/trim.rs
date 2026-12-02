//! Whom to let go when a stream comes down to its limit of live peers.
//!
//! Each tunnel keeps its fastest peers, up to its share, so that the peers
//! kept are spread over the tunnels; of those, the stream keeps as many as
//! it may. A peer that alone holds a piece the player needs always stays.
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};

/// A live peer, as the trim sees it.
#[derive(Clone, Debug)]
pub(crate) struct TrimPeer {
    pub addr: PeerHandle,
    /// The tunnel it is on. A peer on none is ranked by itself.
    pub tunnel: Option<TunnelId>,
    /// Its measured speed in bytes a second, once it has shown one.
    pub speed: Option<f64>,
    /// It alone, of the live peers, holds a piece the player needs.
    pub sole_holder: bool,
}

/// Who, of the live peers, holds each piece the player still needs.
pub(crate) struct Holders {
    needed: Vec<usize>,
    /// For each needed piece: how many peers hold it, and one of them.
    held_by: Vec<(usize, Option<PeerHandle>)>,
}
impl Holders {
    pub fn new(needed: Vec<usize>) -> Self {
        let held_by = vec![(0, None); needed.len()];
        Self { needed, held_by }
    }
    /// A live peer, and which pieces it holds.
    pub fn see(&mut self, peer: PeerHandle, holds: impl Fn(usize) -> bool) {
        for (piece, held_by) in self.needed.iter().zip(&mut self.held_by) {
            if holds(*piece) {
                *held_by = (held_by.0 + 1, Some(peer));
            }
        }
    }
    /// The peers that alone hold some needed piece.
    pub fn sole(self) -> std::collections::HashSet<PeerHandle> {
        self.held_by
            .into_iter()
            .filter_map(|(count, one)| one.filter(|_| count == 1))
            .collect()
    }
}

/// The faster peer first; one that has shown no speed after every one that
/// has; then by address, so that the order is the same every time.
fn faster_first(a: &TrimPeer, b: &TrimPeer) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match (a.speed, b.speed) {
        (Some(x), Some(y)) => y.total_cmp(&x),
        (Some(_), None) => Less,
        (None, Some(_)) => Greater,
        (None, None) => Equal,
    }
    .then(a.addr.cmp(&b.addr))
}

/// The peers to let go so that at most `limit` stay, each tunnel keeping its
/// fastest, at most `share` of them. Nothing while `limit` or fewer are
/// live.
///
/// The peers are ranked within their tunnel, fastest first. Every tunnel's
/// first comes before any tunnel's second, and within a rank the faster
/// comes first: the first `limit` in that order stay, and so does every
/// sole holder, whatever the limit.
pub(crate) fn choose_let_go(peers: &[TrimPeer], share: usize, limit: usize) -> Vec<PeerHandle> {
    if peers.len() <= limit {
        return Vec::new();
    }
    #[derive(PartialEq, Eq, Hash)]
    enum Group {
        Tunnel(TunnelId),
        Alone(PeerHandle),
    }
    let mut groups: std::collections::HashMap<Group, Vec<&TrimPeer>> = Default::default();
    for p in peers {
        let group = p.tunnel.map_or(Group::Alone(p.addr), Group::Tunnel);
        groups.entry(group).or_default().push(p);
    }
    let mut ranked: Vec<(usize, &TrimPeer)> = Vec::new();
    for members in groups.values_mut() {
        members.sort_by(|a, b| faster_first(a, b));
        ranked.extend(members.iter().take(share).copied().enumerate());
    }
    ranked.sort_by(|(rank_a, a), (rank_b, b)| rank_a.cmp(rank_b).then(faster_first(a, b)));
    let kept: std::collections::HashSet<PeerHandle> =
        ranked.iter().take(limit).map(|(_, p)| p.addr).collect();
    peers
        .iter()
        .filter(|p| !p.sole_holder && !kept.contains(&p.addr))
        .map(|p| p.addr)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u16) -> PeerHandle {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    fn peer(n: u16, tunnel: u32, speed: Option<f64>) -> TrimPeer {
        TrimPeer {
            addr: addr(n),
            tunnel: Some(TunnelId(tunnel)),
            speed,
            sole_holder: false,
        }
    }
    fn ports(mut gone: Vec<PeerHandle>) -> Vec<u16> {
        gone.sort();
        gone.iter().map(|a| a.port()).collect()
    }

    #[test]
    fn the_only_peer_with_a_needed_piece_is_a_sole_holder() {
        // Pieces 4 and 7 are needed. The first peer has both, the second
        // only piece 7.
        let mut holders = Holders::new(vec![4, 7]);
        holders.see(addr(1), |piece| piece == 4 || piece == 7);
        holders.see(addr(2), |piece| piece == 7);
        assert_eq!(holders.sole(), [addr(1)].into_iter().collect());
    }

    #[test]
    fn a_piece_two_peers_hold_names_no_one() {
        let mut holders = Holders::new(vec![4, 7]);
        holders.see(addr(1), |_| true);
        holders.see(addr(2), |_| true);
        assert!(holders.sole().is_empty());
    }

    #[test]
    fn a_piece_nobody_holds_names_no_one() {
        let mut holders = Holders::new(vec![4]);
        holders.see(addr(1), |_| false);
        assert!(holders.sole().is_empty());
    }

    #[test]
    fn nothing_is_let_go_at_or_below_the_limit() {
        let peers = [
            peer(1, 0, Some(3.0)),
            peer(2, 0, Some(2.0)),
            peer(3, 0, None),
        ];
        assert!(choose_let_go(&peers, 1, 3).is_empty());
    }

    #[test]
    fn each_circuit_keeps_its_fastest_up_to_the_share() {
        // Tunnel t holds the peers 10t+1, 10t+2 and 10t+3; the third is the
        // fastest.
        let peers: Vec<_> = (0..4u16)
            .flat_map(|t| (1..=3u16).map(move |i| peer(t * 10 + i, u32::from(t), Some(f64::from(i)))))
            .collect();
        assert_eq!(
            ports(choose_let_go(&peers, 1, 4)),
            [1, 2, 11, 12, 21, 22, 31, 32]
        );
    }

    #[test]
    fn a_circuit_of_unknown_peers_keeps_one() {
        let peers = [
            peer(1, 0, None),
            peer(2, 0, None),
            peer(11, 1, Some(5.0)),
            peer(12, 1, Some(4.0)),
            peer(21, 2, Some(3.0)),
            peer(22, 2, Some(2.0)),
        ];
        // One peer a tunnel: the faster of the second and third tunnels',
        // and one of the first's although none there has shown a speed.
        assert_eq!(ports(choose_let_go(&peers, 1, 3)), [2, 12, 22]);
    }

    #[test]
    fn unknown_speeds_go_before_known_ones() {
        // Two tunnels, room for one peer in all: the peer of known speed
        // stays, whatever its address.
        let peers = [peer(1, 0, None), peer(2, 1, Some(0.5))];
        assert_eq!(ports(choose_let_go(&peers, 1, 1)), [1]);
    }

    #[test]
    fn a_sole_holder_is_never_let_go() {
        let mut peers = [
            peer(1, 0, Some(3.0)),
            peer(2, 0, Some(2.0)),
            peer(3, 0, Some(1.0)),
        ];
        peers[2].sole_holder = true;
        // The fastest stays, and the slowest because nobody else has its
        // piece: the limit of one gives way.
        assert_eq!(ports(choose_let_go(&peers, 1, 1)), [2]);
    }

    #[test]
    fn the_limit_holds_when_circuits_do_not_divide_it() {
        // 20 tunnels of three peers. On tunnel t the first runs at 300 + t,
        // the second at 200 + t and the third at 100 + t.
        let peers: Vec<_> = (0..20u16)
            .flat_map(|t| {
                (1..=3u16).map(move |i| {
                    peer(
                        t * 10 + i,
                        u32::from(t),
                        Some(f64::from(400 - 100 * i32::from(i)) + f64::from(t)),
                    )
                })
            })
            .collect();
        let gone = ports(choose_let_go(&peers, 2, 32));
        // Kept: all 20 fastest, and the 12 fastest seconds (tunnels 8 to 19).
        let mut want: Vec<u16> = (0..20u16)
            .flat_map(|t| (1..=3u16).map(move |i| (t, i)))
            .filter(|(t, i)| !(*i == 1 || (*i == 2 && *t >= 8)))
            .map(|(t, i)| t * 10 + i)
            .collect();
        want.sort();
        assert_eq!(gone.len(), 60 - 32);
        assert_eq!(gone, want);
    }

    #[test]
    fn a_peer_on_no_tunnel_is_ranked_by_itself() {
        let mut peers = [peer(1, 0, Some(1.0)), peer(2, 0, Some(2.0))];
        peers[0].tunnel = None;
        peers[1].tunnel = None;
        // Each is the first of its own group; the slower goes.
        assert_eq!(ports(choose_let_go(&peers, 1, 1)), [1]);
    }
}
