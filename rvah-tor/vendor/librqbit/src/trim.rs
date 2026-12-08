//! Whom to let go when a stream comes down to its limit of live peers.
//!
//! Each tunnel keeps its best peers, up to its share, so that the peers kept
//! are spread over the tunnels; of those, the stream keeps as many as it
//! may. Among them a peer that has delivered comes before one that has
//! not (this decides only where a tunnel's share is more than one: with one
//! peer to a tunnel and as many peers as tunnels, every tunnel's best
//! stays). Within a tunnel a peer that has the whole file comes before one
//! that has part of it, and after that the faster comes first. No piece the player needs is
//! left without a holder: where none of the peers kept has it, its best
//! holder stays as well, whatever the limit.
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};

/// Which of the pieces the player still needs a peer holds.
#[derive(Clone, Debug)]
pub(crate) enum Holds {
    /// The whole file: a seeder.
    Everything,
    /// One entry for each needed piece, in the order the trim counts them.
    These(Vec<bool>),
}
impl Holds {
    fn has(&self, needed: usize) -> bool {
        match self {
            Holds::Everything => true,
            Holds::These(held) => held.get(needed).copied().unwrap_or(false),
        }
    }
}

/// A live peer on one of the stream's tunnels, as the trim sees it.
#[derive(Clone, Debug)]
pub(crate) struct TrimPeer {
    pub addr: PeerHandle,
    pub tunnel: TunnelId,
    /// Its measured speed in bytes a second, once it has shown one.
    pub speed: Option<f64>,
    pub holds: Holds,
}

/// The better peer first: one that has the whole file before one that has
/// part of it; then the faster, one that has shown no speed after every one
/// that has; then by address, so that the order is the same every time.
fn better_first(a: &TrimPeer, b: &TrimPeer) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let whole = |p: &TrimPeer| !matches!(p.holds, Holds::Everything);
    whole(a)
        .cmp(&whole(b))
        .then(match (a.speed, b.speed) {
            (Some(x), Some(y)) => y.total_cmp(&x),
            (Some(_), None) => Less,
            (None, Some(_)) => Greater,
            (None, None) => Equal,
        })
        .then(a.addr.cmp(&b.addr))
}

/// The peers to let go so that at most `limit` stay, each tunnel keeping its
/// best, at most `share` of them. Nothing while `limit` or fewer are live.
///
/// The peers are ranked within their tunnel, best first. Those that have
/// shown a speed come before those that have not; then every tunnel's
/// first comes before any tunnel's second, and within a rank the better
/// comes first: the first `limit` in that order stay. Then, for each of the
/// `needed` pieces that none of those holds, its best holder stays too,
/// whatever the limit: the stream is full afterwards and dials nobody, so a
/// piece without a holder would not arrive.
pub(crate) fn choose_let_go(
    peers: &[TrimPeer],
    needed: usize,
    share: usize,
    limit: usize,
) -> Vec<PeerHandle> {
    if peers.len() <= limit {
        return Vec::new();
    }
    let mut tunnels: std::collections::HashMap<TunnelId, Vec<&TrimPeer>> = Default::default();
    for p in peers {
        tunnels.entry(p.tunnel).or_default().push(p);
    }
    let mut ranked: Vec<(usize, &TrimPeer)> = Vec::new();
    for members in tunnels.values_mut() {
        members.sort_by(|a, b| better_first(a, b));
        ranked.extend(members.iter().take(share).copied().enumerate());
    }
    // One that has delivered before one that has not, whatever its tunnel:
    // a tunnel whose peers answered and brought nothing would otherwise
    // keep one of them in the place of a peer that delivers.
    ranked.sort_by(|(rank_a, a), (rank_b, b)| {
        a.speed
            .is_none()
            .cmp(&b.speed.is_none())
            .then(rank_a.cmp(rank_b))
            .then(better_first(a, b))
    });
    let mut kept: Vec<&TrimPeer> = ranked.iter().take(limit).map(|(_, p)| *p).collect();
    // A seeder among those kept holds every piece.
    if !kept.iter().any(|p| matches!(p.holds, Holds::Everything)) {
        for piece in 0..needed {
            if kept.iter().any(|p| p.holds.has(piece)) {
                continue;
            }
            let holder = peers
                .iter()
                .filter(|p| p.holds.has(piece))
                .min_by(|a, b| better_first(a, b));
            if let Some(holder) = holder {
                kept.push(holder);
            }
        }
    }
    let kept: std::collections::HashSet<PeerHandle> = kept.iter().map(|p| p.addr).collect();
    peers
        .iter()
        .filter(|p| !kept.contains(&p.addr))
        .map(|p| p.addr)
        .collect()
}

/// The peers to move so that tunnels without a peer get one: at most
/// `free` of those that share a tunnel with more peers than its `share`.
///
/// Peers that came during the start stay where they connected, several to
/// a tunnel, and a stream that holds all the peers it may gives a fresh
/// tunnel none. A tunnel carries about what one peer delivers, so a peer
/// that shares one is worth more on a tunnel of its own. Each tunnel keeps
/// its best, up to its share; of the others the worst go first, since one
/// that is let go may not answer again. A peer that alone holds a piece the
/// player needs stays: it would be gone for the seconds the move takes.
pub(crate) fn choose_spread(
    peers: &[TrimPeer],
    needed: usize,
    share: usize,
    free: usize,
) -> Vec<PeerHandle> {
    if free == 0 {
        return Vec::new();
    }
    let mut tunnels: std::collections::HashMap<TunnelId, Vec<&TrimPeer>> = Default::default();
    for p in peers {
        tunnels.entry(p.tunnel).or_default().push(p);
    }
    let mut sharing: Vec<&TrimPeer> = Vec::new();
    for members in tunnels.values_mut() {
        members.sort_by(|a, b| better_first(a, b));
        sharing.extend(members.iter().skip(share).copied());
    }
    // The worst first.
    sharing.sort_by(|a, b| better_first(b, a));
    let alone = |p: &TrimPeer| {
        (0..needed).any(|piece| {
            p.holds.has(piece) && peers.iter().filter(|other| other.holds.has(piece)).count() == 1
        })
    };
    sharing
        .into_iter()
        .filter(|p| !alone(p))
        .take(free)
        .map(|p| p.addr)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u16) -> PeerHandle {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    /// A seeder.
    fn peer(n: u16, tunnel: u32, speed: Option<f64>) -> TrimPeer {
        TrimPeer {
            addr: addr(n),
            tunnel: TunnelId(tunnel),
            speed,
            holds: Holds::Everything,
        }
    }
    /// A peer with part of the file: `held[i]` says whether it has the
    /// `i`th needed piece.
    fn part(n: u16, tunnel: u32, speed: Option<f64>, held: &[bool]) -> TrimPeer {
        TrimPeer {
            holds: Holds::These(held.to_vec()),
            ..peer(n, tunnel, speed)
        }
    }
    fn ports(mut gone: Vec<PeerHandle>) -> Vec<u16> {
        gone.sort();
        gone.iter().map(|a| a.port()).collect()
    }

    #[test]
    fn peers_bunched_on_a_tunnel_are_moved_while_tunnels_carry_none() {
        // 32 peers that came during the start can sit on thirteen tunnels.
        // The stream is full then, and the fresh tunnels that replaced the
        // silent ones never got a peer: a tunnel carries about what one
        // peer delivers, so the stream ran on thirteen tunnels' worth.
        let peers = [
            peer(1, 0, Some(9.0)),
            peer(2, 0, Some(3.0)),
            peer(3, 0, Some(5.0)),
            peer(11, 1, Some(4.0)),
            peer(12, 1, Some(8.0)),
            peer(21, 2, Some(7.0)),
        ];
        // Two tunnels carry none: the two slowest of those that share one go.
        assert_eq!(ports(choose_spread(&peers, 0, 1, 2)), [2, 11]);
        // With room for every one that shares, all of them go and each
        // tunnel keeps its fastest.
        assert_eq!(ports(choose_spread(&peers, 0, 1, 9)), [2, 3, 11]);
        // No tunnel without a peer: nobody moves.
        assert!(choose_spread(&peers, 0, 1, 0).is_empty());
        // Two to a tunnel allowed: only the third of the first tunnel shares.
        assert_eq!(ports(choose_spread(&peers, 0, 2, 5)), [2]);
    }

    #[test]
    fn a_peer_that_alone_holds_a_needed_piece_is_not_moved() {
        // It would be gone for the seconds the move takes, and with it the
        // piece the player waits for.
        let peers = [
            part(1, 0, Some(9.0), &[false, true]),
            part(2, 0, Some(1.0), &[true, false]),
            part(3, 0, Some(2.0), &[false, true]),
        ];
        assert_eq!(ports(choose_spread(&peers, 2, 1, 2)), [3]);
    }

    #[test]
    fn peers_that_have_shown_no_speed_move_before_those_that_have() {
        let peers = [
            peer(1, 0, Some(1.0)),
            peer(2, 0, None),
            peer(3, 0, Some(2.0)),
        ];
        assert_eq!(ports(choose_spread(&peers, 0, 1, 1)), [2]);
    }

    #[test]
    fn nothing_is_let_go_at_or_below_the_limit() {
        let peers = [
            peer(1, 0, Some(3.0)),
            peer(2, 0, Some(2.0)),
            peer(3, 0, None),
        ];
        assert!(choose_let_go(&peers, 4, 1, 3).is_empty());
    }

    #[test]
    fn each_circuit_keeps_its_fastest_up_to_the_share() {
        // Tunnel t holds the peers 10t+1, 10t+2 and 10t+3; the third is the
        // fastest.
        let peers: Vec<_> = (0..4u16)
            .flat_map(|t| {
                (1..=3u16).map(move |i| peer(t * 10 + i, u32::from(t), Some(f64::from(i))))
            })
            .collect();
        assert_eq!(
            ports(choose_let_go(&peers, 4, 1, 4)),
            [1, 2, 11, 12, 21, 22, 31, 32]
        );
    }

    #[test]
    fn a_peer_that_has_delivered_stays_before_one_that_has_not_whatever_its_tunnel() {
        // Two tunnels whose peers deliver and one whose peers answered and
        // brought nothing. With room for four, the four that deliver stay:
        // a silent tunnel's first peer does not take a delivering one's
        // place for being first on its tunnel.
        let peers = [
            peer(1, 0, None),
            peer(2, 0, None),
            peer(11, 1, Some(5.0)),
            peer(12, 1, Some(4.0)),
            peer(21, 2, Some(3.0)),
            peer(22, 2, Some(2.0)),
        ];
        assert_eq!(ports(choose_let_go(&peers, 4, 2, 4)), [1, 2]);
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
        assert_eq!(ports(choose_let_go(&peers, 4, 1, 3)), [2, 12, 22]);
    }

    #[test]
    fn unknown_speeds_go_before_known_ones() {
        // Two tunnels, room for one peer in all: the peer of known speed
        // stays, whatever its address.
        let peers = [peer(1, 0, None), peer(2, 1, Some(0.5))];
        assert_eq!(ports(choose_let_go(&peers, 4, 1, 1)), [1]);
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
        let gone = ports(choose_let_go(&peers, 4, 2, 32));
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
    fn a_needed_piece_keeps_its_only_holder() {
        // Two pieces are needed. Only the slowest peer has the second.
        let peers = [
            part(1, 0, Some(3.0), &[true, false]),
            part(2, 0, Some(2.0), &[true, false]),
            part(3, 0, Some(1.0), &[true, true]),
        ];
        // The fastest stays, and the slowest because nobody else has its
        // piece: the limit of one gives way.
        assert_eq!(ports(choose_let_go(&peers, 2, 1, 1)), [2]);
    }

    #[test]
    fn a_needed_piece_with_two_holders_keeps_the_faster_of_them() {
        // The fastest peer lacks the one needed piece; two slower peers
        // have it. Letting both go would leave it with nobody to ask.
        let peers = [
            part(1, 0, Some(3.0), &[false]),
            part(2, 0, Some(2.0), &[true]),
            part(3, 0, Some(1.0), &[true]),
        ];
        assert_eq!(ports(choose_let_go(&peers, 1, 1, 1)), [3]);
    }

    #[test]
    fn a_piece_nobody_holds_keeps_no_one_extra() {
        let peers = [
            part(1, 0, Some(3.0), &[false]),
            part(2, 0, Some(2.0), &[false]),
        ];
        assert_eq!(ports(choose_let_go(&peers, 1, 1, 1)), [2]);
    }

    #[test]
    fn a_seeder_is_kept_before_a_faster_peer_with_part_of_the_file() {
        // Both have what is needed now. The slower one has the whole file,
        // and with it everything the player will need later.
        let peers = [part(1, 0, Some(9.0), &[true]), peer(2, 0, Some(1.0))];
        assert_eq!(ports(choose_let_go(&peers, 1, 1, 1)), [1]);
    }
}
