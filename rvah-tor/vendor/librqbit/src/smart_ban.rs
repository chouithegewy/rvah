//! Which peer sent a bad block.
//!
//! A piece has one checksum, and its blocks come from many peers on many
//! tunnels. When the check fails, nothing says which block was bad. So a
//! digest of each block of the failed copy is kept with who sent it and
//! through which tunnel; when the piece later passes, every block that
//! differs from the good copy names its sender. (libtorrent calls this
//! "smart ban".)
//!
//! A bad block can be the peer's doing or the tunnel's: Tor protects the
//! bytes only as far as the exit relay. So the tunnel is replaced at once,
//! and the sender gets a strike; a second strike through another tunnel is
//! the peer's own, and it is banned.
//!
//! All that needs the piece to pass once. A sender that spoils every
//! block has a hand in every copy of a piece that all peers share in, and
//! then none passes. So a failed copy also says what it can at once
//! ([`Advice`]): a copy from one sender names it; several failed copies,
//! compared with each other, say whom to pass over for the next; and
//! after as many as are kept, one sender fetches the next alone.
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};
use librqbit_core::constants::CHUNK_SIZE;
use sha1w::{ISha1, Sha1};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    net::IpAddr,
};

/// Failed pieces whose blocks are remembered at one time.
pub(crate) const MAX_FAILED_PIECES: usize = 8;
/// Failed copies remembered of one piece: the oldest goes first. After
/// as many, the next copy is left to one sender.
const MAX_COPIES: usize = 4;

/// The SHA-1 of each block of a piece; the last may be short.
pub(crate) fn digests_of(piece: &[u8]) -> Vec<[u8; 20]> {
    piece
        .chunks(CHUNK_SIZE as usize)
        .map(|block| {
            let mut h = Sha1::new();
            h.update(block);
            h.finish()
        })
        .collect()
}

/// One block of a failed copy of a piece.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub block: u32,
    pub digest: [u8; 20],
    pub peer: PeerHandle,
    /// The tunnel it came through, where that is known.
    pub tunnel: Option<TunnelId>,
}

/// What a failed copy says at once, before its piece has passed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Advice {
    /// The whole copy came from this sender through this tunnel: one of
    /// its blocks was bad, whichever. It is named now, and the copy is not
    /// kept.
    pub proven: Option<(PeerHandle, Option<TunnelId>)>,
    /// The senders to pass over while the piece is fetched again, where
    /// the failed copies point at some of their senders and not at all.
    /// In address order.
    pub pass_over: Vec<PeerHandle>,
    /// The piece has failed as often as copies of it are kept: the next
    /// copy is one sender's alone, so that it shows by itself. The senders
    /// of the last copy, the one to choose first; the scheduler takes the
    /// first that is still there. Empty: the piece is left to nobody.
    pub alone: Vec<PeerHandle>,
}

/// The failed copies of pieces not yet fetched again and found good.
#[derive(Default)]
pub(crate) struct Suspects {
    pieces: VecDeque<(u32, Vec<Vec<Record>>)>,
}
impl Suspects {
    /// A copy of `piece` failed its check: remember its blocks, and say
    /// what they tell already.
    ///
    /// `place` says where a piece comes in the order things are fetched,
    /// or `None` if it is no longer fetched. A remembered piece keeps its
    /// place here until it passes, as long as it is fetched and no piece
    /// that comes before all the remembered ones needs the room. A piece
    /// that finds no room is not remembered: it is fetched again all the
    /// same, and nobody is named for it. (Were the oldest dropped instead,
    /// more failing pieces than places would each lose their first copy
    /// before the second came, and none could ever be compared.)
    pub fn failed(
        &mut self,
        piece: u32,
        records: Vec<Record>,
        place: impl Fn(u32) -> Option<usize>,
    ) -> Advice {
        let Some(first) = records.first() else {
            return Advice::default();
        };
        // One sender through one tunnel: nothing to compare, it sent the
        // bad block.
        let sender = (first.peer, first.tunnel);
        if records.iter().all(|r| (r.peer, r.tunnel) == sender) {
            return Advice {
                proven: Some(sender),
                // The next copy is for somebody else, if there is anybody.
                pass_over: vec![sender.0],
                alone: Vec::new(),
            };
        }
        if let Some((_, copies)) = self.pieces.iter_mut().find(|(p, _)| *p == piece) {
            copies.push(records);
            if copies.len() > MAX_COPIES {
                copies.remove(0);
            }
            let pass_over = pointed_at(copies);
            // As many failed copies as are kept, and the piece still does
            // not pass: the comparison is not getting anywhere (two senders
            // only, peers that agree on bad data, a sender let back in too
            // soon). One sender fetches the next copy alone: it passes, and
            // the copies kept are compared with it; or it fails, and that
            // sender is named at once.
            let alone = match copies.last() {
                Some(latest) if copies.len() >= MAX_COPIES => left_to(latest, &pass_over),
                _ => Vec::new(),
            };
            return Advice {
                proven: None,
                pass_over,
                alone,
            };
        }
        if self.pieces.len() >= MAX_FAILED_PIECES {
            // The oldest that the player has moved away from makes room.
            // Failing that, the one fetched last of all, if this piece
            // comes before it: the piece the player waits for is the one
            // that has to pass, and pieces further on (the far end of the
            // read-ahead, spare work) are not even asked for while the
            // stream is short.
            let gone = self
                .pieces
                .iter()
                .position(|(p, _)| place(*p).is_none())
                .or_else(|| {
                    let mine = place(piece)?;
                    let (at, last) = self
                        .pieces
                        .iter()
                        .enumerate()
                        .filter_map(|(at, (p, _))| Some((at, place(*p)?)))
                        .max_by_key(|(_, place)| *place)?;
                    (mine < last).then_some(at)
                });
            let Some(gone) = gone else {
                return Advice::default();
            };
            self.pieces.remove(gone);
        }
        self.pieces.push_back((piece, vec![records]));
        Advice::default()
    }
    pub fn contains(&self, piece: u32) -> bool {
        self.pieces.iter().any(|(p, _)| *p == piece)
    }
    /// `piece` passed its check with these block digests. Returns, for each
    /// failed copy remembered, every sender of a block that differs from
    /// the good one, once for each copy, and forgets the piece.
    pub fn passed(
        &mut self,
        piece: u32,
        digests: &[[u8; 20]],
    ) -> Vec<(PeerHandle, Option<TunnelId>)> {
        let Some(at) = self.pieces.iter().position(|(p, _)| *p == piece) else {
            return Vec::new();
        };
        let (_, copies) = self.pieces.remove(at).expect("found just above");
        let mut named = Vec::new();
        for copy in copies {
            let mut in_this_copy = Vec::new();
            for record in copy {
                let differs = digests
                    .get(record.block as usize)
                    .is_some_and(|good| *good != record.digest);
                let sender = (record.peer, record.tunnel);
                if differs && !in_this_copy.contains(&sender) {
                    in_this_copy.push(sender);
                }
            }
            named.extend(in_this_copy);
        }
        named
    }
}

/// The senders that the failed copies of one piece point at.
///
/// Every failed copy holds a bad block, and a piece that every peer had a
/// hand in cannot pass while the sender of its bad blocks keeps sending
/// them: passing over all the senders leaves nobody, and passing over
/// none lets it spoil the next copy too. But the copies can be compared
/// with each other, block by block:
///
/// - Two senders whose versions of a block differ: one of them sent a bad
///   one. Both are doubted.
/// - A version that two peers sent alike is taken as good, and a sender
///   of another version of that block as contradicted: the others are
///   cleared of it.
///
/// Where anybody is contradicted, the contradicted are passed over;
/// otherwise the doubted. This proves nothing (peers that agree on bad
/// data would clear each other), so nobody is struck for it: it only
/// decides who fetches the next copy, and the comparison with the copy
/// that passes names the sender.
fn pointed_at(copies: &[Vec<Record>]) -> Vec<PeerHandle> {
    // For each block, its versions and who sent each.
    let mut blocks: HashMap<u32, Vec<([u8; 20], Vec<PeerHandle>)>> = HashMap::new();
    for record in copies.iter().flatten() {
        let versions = blocks.entry(record.block).or_default();
        let at = versions
            .iter()
            .position(|(digest, _)| *digest == record.digest)
            .unwrap_or_else(|| {
                versions.push((record.digest, Vec::new()));
                versions.len() - 1
            });
        let senders = &mut versions[at].1;
        if !senders.contains(&record.peer) {
            senders.push(record.peer);
        }
    }
    let (mut contradicted, mut doubted) = (BTreeSet::new(), BTreeSet::new());
    for versions in blocks.values() {
        if versions.len() < 2 {
            continue;
        }
        let settled = versions.iter().any(|(_, senders)| senders.len() > 1);
        for (_, senders) in versions {
            if let [alone] = senders[..] {
                if settled {
                    contradicted.insert(alone);
                } else {
                    doubted.insert(alone);
                }
            }
        }
    }
    if contradicted.is_empty() {
        doubted.into_iter().collect()
    } else {
        contradicted.into_iter().collect()
    }
}

/// The senders that may fetch the next copy alone, the one to choose
/// first: those the copies do not point at before those they do, and
/// within each the one that sent most of the latest copy, so that it has
/// the piece and is the quickest with it. Of two that sent as much, the
/// first in address order.
fn left_to(latest: &[Record], pass_over: &[PeerHandle]) -> Vec<PeerHandle> {
    let mut blocks: BTreeMap<PeerHandle, usize> = BTreeMap::new();
    for record in latest {
        *blocks.entry(record.peer).or_default() += 1;
    }
    let mut order: Vec<_> = blocks.into_iter().collect();
    order.sort_by_key(|(peer, count)| (pass_over.contains(peer), Reverse(*count), *peer));
    order.into_iter().map(|(peer, _)| peer).collect()
}

/// What a strike came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Counted. The bad block may have been the tunnel's doing.
    Struck,
    /// Bad blocks through two tunnels: the peer's own doing. It is banned
    /// from now on; this is said once.
    Banned,
}

/// Strikes against peers, by IP address, and those banned.
#[derive(Default)]
pub(crate) struct Strikes {
    /// The tunnels a peer's bad blocks came through.
    through: HashMap<IpAddr, HashSet<TunnelId>>,
    banned: HashSet<IpAddr>,
}
impl Strikes {
    /// `peer` sent a bad block through `tunnel`.
    pub fn strike(&mut self, peer: PeerHandle, tunnel: Option<TunnelId>) -> Verdict {
        let ip = peer.ip();
        let through = self.through.entry(ip).or_default();
        // Through another tunnel than an earlier bad block: not the exit's
        // doing. A strike whose tunnel is not known proves nothing more.
        let banned = tunnel.is_some_and(|now| through.iter().any(|earlier| *earlier != now));
        through.extend(tunnel);
        // Reported once: later strikes against a banned host are strikes.
        if banned && self.banned.insert(ip) {
            Verdict::Banned
        } else {
            Verdict::Struck
        }
    }
    pub fn is_banned(&self, ip: IpAddr) -> bool {
        self.banned.contains(&ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u16) -> PeerHandle {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    /// The digest of a block filled with `fill`.
    fn digest(fill: u8) -> [u8; 20] {
        [fill; 20]
    }
    /// Every remembered piece is still being fetched, in the order of the
    /// piece numbers.
    fn fetched(piece: u32) -> Option<usize> {
        Some(piece as usize)
    }
    fn record(block: u32, fill: u8, peer: u16, tunnel: u32) -> Record {
        Record {
            block,
            digest: digest(fill),
            peer: addr(peer),
            tunnel: Some(TunnelId(tunnel)),
        }
    }

    #[test]
    fn a_block_that_differs_names_its_sender() {
        let mut s = Suspects::default();
        // The first block came from peer 1, the second from peer 2.
        s.failed(7, vec![record(0, 1, 1, 10), record(1, 9, 2, 20)], fetched);
        assert!(s.contains(7));
        // The good copy: the second block is not what peer 2 sent.
        let named = s.passed(7, &[digest(1), digest(2)]);
        assert_eq!(named, vec![(addr(2), Some(TunnelId(20)))]);
        assert!(!s.contains(7));
    }

    #[test]
    fn a_block_that_matches_clears_its_sender() {
        let mut s = Suspects::default();
        s.failed(7, vec![record(0, 1, 1, 10), record(1, 2, 2, 20)], fetched);
        // Both blocks were good: the failure was in blocks not recorded.
        assert!(s.passed(7, &[digest(1), digest(2)]).is_empty());
    }

    #[test]
    fn one_strike_per_sender_per_failed_copy() {
        let mut s = Suspects::default();
        s.failed(
            7,
            vec![record(0, 8, 1, 10), record(1, 9, 1, 10), record(2, 3, 2, 20)],
            fetched,
        );
        // Peer 1 sent two bad blocks of the one copy.
        let named = s.passed(7, &[digest(1), digest(2), digest(3)]);
        assert_eq!(named, vec![(addr(1), Some(TunnelId(10)))]);
    }

    #[test]
    fn two_failed_copies_are_both_compared() {
        let mut s = Suspects::default();
        // The piece failed twice before it passed: peer 1's block was bad
        // in the first copy, peer 2's in the second.
        s.failed(7, vec![record(0, 9, 1, 10), record(1, 2, 3, 30)], fetched);
        s.failed(7, vec![record(0, 1, 3, 30), record(1, 9, 2, 20)], fetched);
        let mut named = s.passed(7, &[digest(1), digest(2)]);
        named.sort();
        assert_eq!(
            named,
            vec![(addr(1), Some(TunnelId(10))), (addr(2), Some(TunnelId(20)))]
        );
    }

    #[test]
    fn a_ninth_failed_piece_is_not_remembered_while_the_eight_are_fetched() {
        let mut s = Suspects::default();
        let ninth = MAX_FAILED_PIECES as u32;
        for piece in 0..=ninth {
            s.failed(piece, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        }
        // The eight keep their place: a piece that lost its first copy to a
        // newer piece could never be compared with its second.
        assert!((0..ninth).all(|piece| s.contains(piece)));
        assert!(!s.contains(ninth));
        // Nobody is named for the ninth.
        assert!(s.passed(ninth, &[digest(1), digest(2)]).is_empty());
        // Once one of the eight has passed, there is room again.
        s.passed(3, &[digest(1), digest(2)]);
        s.failed(ninth, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        assert!(s.contains(ninth));
    }

    #[test]
    fn a_piece_earlier_in_the_film_takes_the_place_of_the_latest_remembered() {
        let mut s = Suspects::default();
        // Eight pieces further on failed first: spare work, or the far end
        // of the read-ahead, while the player was content.
        for piece in 10..10 + MAX_FAILED_PIECES as u32 {
            s.failed(piece, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        }
        // Now the piece the player waits for fails. It is the one that has
        // to pass: it is remembered, in the place of the furthest away.
        s.failed(3, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        assert!(s.contains(3));
        assert!(!s.contains(17), "the furthest away makes room");
        assert!((10..17).all(|piece| s.contains(piece)));
        // One further on than all that are remembered is still left out.
        s.failed(40, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        assert!(!s.contains(40));
    }

    #[test]
    fn a_ninth_failed_piece_takes_the_place_of_the_oldest_no_longer_fetched() {
        let mut s = Suspects::default();
        let ninth = MAX_FAILED_PIECES as u32;
        for piece in 0..ninth {
            s.failed(piece, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        }
        // The player has moved on: pieces 2 and 5 are no longer fetched.
        let moved_on = |piece: u32| (piece != 2 && piece != 5).then_some(piece as usize);
        s.failed(ninth, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], moved_on);
        assert!(!s.contains(2), "the oldest of the two goes");
        assert!(s.contains(5) && s.contains(ninth));
        assert!(s.contains(0), "a piece still fetched stays, however old");
    }

    #[test]
    fn a_piece_that_keeps_failing_keeps_its_latest_copies() {
        let mut s = Suspects::default();
        for copy in 0..=MAX_COPIES as u16 {
            s.failed(7, vec![record(0, 9, copy + 1, 10), record(1, 2, 100, 20)], fetched);
        }
        // The first copy's sender is forgotten; the later ones are named.
        let named = s.passed(7, &[digest(1), digest(2)]);
        assert_eq!(named.len(), MAX_COPIES);
        assert!(!named.contains(&(addr(1), Some(TunnelId(10)))));
    }

    #[test]
    fn a_copy_from_one_sender_through_one_tunnel_names_it_at_once() {
        let mut s = Suspects::default();
        // Every block of the copy came from peer 1 through tunnel 10: one
        // of them was bad, whichever, and nobody else had a hand in it.
        let advice = s.failed(7, vec![record(0, 1, 1, 10), record(1, 9, 1, 10)], fetched);
        assert_eq!(advice.proven, Some((addr(1), Some(TunnelId(10)))));
        // The next copy is for somebody else, if there is anybody.
        assert_eq!(advice.pass_over, vec![addr(1)]);
        // Nothing is kept to compare: it would name the same sender again.
        assert!(!s.contains(7));
    }

    #[test]
    fn a_copy_from_one_peer_through_two_tunnels_waits_for_the_comparison() {
        let mut s = Suspects::default();
        // The peer came back through another tunnel half way: which
        // tunnel's block was bad is not known yet.
        let advice = s.failed(7, vec![record(0, 1, 1, 10), record(1, 9, 1, 11)], fetched);
        assert_eq!(advice, Advice::default());
        assert_eq!(
            s.passed(7, &[digest(1), digest(2)]),
            vec![(addr(1), Some(TunnelId(11)))]
        );
    }

    #[test]
    fn a_copy_with_no_block_known_is_not_kept() {
        let mut s = Suspects::default();
        assert_eq!(s.failed(7, Vec::new(), fetched), Advice::default());
        assert!(!s.contains(7));
    }

    #[test]
    fn one_failed_copy_points_at_none_of_its_senders() {
        let mut s = Suspects::default();
        let advice = s.failed(7, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        assert_eq!(advice, Advice::default());
        assert!(s.contains(7));
    }

    #[test]
    fn after_two_copies_the_senders_whose_blocks_differ_are_passed_over() {
        let mut s = Suspects::default();
        // Block 0 came from peer 1, then from peer 2, and differs: one of
        // the two is bad. Block 1 is the same from peers 2 and 3, and
        // block 2 came from peer 4 both times.
        s.failed(
            7,
            vec![record(0, 9, 1, 10), record(1, 2, 2, 20), record(2, 3, 4, 40)],
            fetched,
        );
        let advice = s.failed(
            7,
            vec![record(0, 1, 2, 20), record(1, 2, 3, 30), record(2, 3, 4, 40)],
            fetched,
        );
        assert_eq!(advice.proven, None);
        assert_eq!(advice.pass_over, vec![addr(1), addr(2)]);
    }

    #[test]
    fn a_block_two_peers_sent_alike_clears_them_and_leaves_the_odd_one() {
        let mut s = Suspects::default();
        // Three copies. Peer 1's blocks are never what the others sent.
        s.failed(
            7,
            vec![record(0, 9, 1, 10), record(1, 2, 2, 20), record(2, 5, 2, 20)],
            fetched,
        );
        s.failed(
            7,
            vec![record(0, 1, 2, 20), record(1, 2, 3, 30), record(2, 6, 3, 30)],
            fetched,
        );
        let advice = s.failed(
            7,
            vec![record(0, 1, 3, 30), record(1, 8, 1, 10), record(2, 5, 2, 20)],
            fetched,
        );
        // Blocks 0 and 1: two peers sent the same, peer 1 something else.
        // Block 2: peers 2 and 3 differ and nobody settles it, which counts
        // for nothing beside a sender that two others contradict.
        assert_eq!(advice.pass_over, vec![addr(1)]);
    }

    #[test]
    fn the_same_block_twice_from_one_peer_proves_nothing() {
        let mut s = Suspects::default();
        s.failed(7, vec![record(0, 9, 1, 10), record(1, 2, 2, 20)], fetched);
        // Peer 1 sent block 0 again, the same: nobody else has sent it.
        let advice = s.failed(7, vec![record(0, 9, 1, 10), record(1, 2, 3, 30)], fetched);
        assert_eq!(advice, Advice::default());
    }

    #[test]
    fn the_fourth_failed_copy_leaves_the_next_to_the_sender_of_most_of_it() {
        let mut s = Suspects::default();
        // Two peers only: wherever both have sent a block, the two differ,
        // and nobody can say which of them is right.
        let block = |n: u32, peer: u16| record(n, 10 * (n as u8 + 1) + peer as u8, peer, 10);
        let mixed = |first: u16, second: u16| vec![block(0, first), block(1, second), block(2, first)];
        for (first, second) in [(1, 2), (2, 1), (1, 2)] {
            let advice = s.failed(7, mixed(first, second), fetched);
            assert!(advice.alone.is_empty(), "the comparison has its turn first");
        }
        // As many failed copies as are kept. Peer 2 sent two of the three
        // blocks of the last.
        let advice = s.failed(7, mixed(2, 1), fetched);
        assert_eq!(advice.pass_over, vec![addr(1), addr(2)]);
        // Peer 2 first; peer 1 if peer 2 has gone meanwhile.
        assert_eq!(advice.alone, vec![addr(2), addr(1)]);
    }

    #[test]
    fn the_copy_is_left_to_a_sender_the_copies_do_not_point_at() {
        let mut s = Suspects::default();
        // Peer 1's blocks are never what peers 2 and 3 send alike.
        let copies = [
            [(1, 9), (2, 2), (2, 3), (3, 4)],
            [(2, 1), (3, 2), (1, 8), (3, 4)],
            [(3, 1), (1, 7), (3, 3), (2, 4)],
            // Peer 1 sent half of the last copy, the others a block each.
            [(1, 9), (1, 7), (2, 3), (3, 4)],
        ];
        let mut last = Advice::default();
        for copy in copies {
            let records = copy
                .iter()
                .enumerate()
                .map(|(block, (peer, fill))| record(block as u32, *fill, *peer, 10))
                .collect();
            last = s.failed(7, records, fetched);
        }
        assert_eq!(last.pass_over, vec![addr(1)]);
        // Not peer 1 first, although it sent most: the others, in address
        // order as they sent as much, and peer 1 only if both are gone.
        assert_eq!(last.alone, vec![addr(2), addr(3), addr(1)]);
    }

    #[test]
    fn a_second_strike_through_another_circuit_bans() {
        let mut s = Strikes::default();
        assert_eq!(s.strike(addr(1), Some(TunnelId(10))), Verdict::Struck);
        assert!(!s.is_banned(addr(1).ip()));
        assert_eq!(s.strike(addr(1), Some(TunnelId(11))), Verdict::Banned);
        assert!(s.is_banned(addr(1).ip()));
    }

    #[test]
    fn a_ban_is_reported_once() {
        let mut s = Strikes::default();
        s.strike(addr(1), Some(TunnelId(10)));
        assert_eq!(s.strike(addr(1), Some(TunnelId(11))), Verdict::Banned);
        // Bad blocks traced to it afterwards are strikes, not new bans.
        assert_eq!(s.strike(addr(1), Some(TunnelId(12))), Verdict::Struck);
        assert_eq!(s.strike(addr(1), None), Verdict::Struck);
        assert!(s.is_banned(addr(1).ip()));
    }

    #[test]
    fn a_second_strike_through_the_same_circuit_does_not_ban() {
        let mut s = Strikes::default();
        assert_eq!(s.strike(addr(1), Some(TunnelId(10))), Verdict::Struck);
        // The tunnel's exit may have spoilt both.
        assert_eq!(s.strike(addr(1), Some(TunnelId(10))), Verdict::Struck);
        assert!(!s.is_banned(addr(1).ip()));
    }

    #[test]
    fn a_strike_with_no_known_circuit_does_not_ban() {
        let mut s = Strikes::default();
        assert_eq!(s.strike(addr(1), Some(TunnelId(10))), Verdict::Struck);
        assert_eq!(s.strike(addr(1), None), Verdict::Struck);
        assert_eq!(s.strike(addr(1), None), Verdict::Struck);
        assert!(!s.is_banned(addr(1).ip()));
    }

    #[test]
    fn a_ban_is_by_ip() {
        let mut s = Strikes::default();
        let other: PeerHandle = (std::net::Ipv4Addr::new(127, 0, 0, 2), 1).into();
        s.strike(addr(1), Some(TunnelId(10)));
        // The same host from another port, through another tunnel.
        assert_eq!(s.strike(addr(2), Some(TunnelId(11))), Verdict::Banned);
        assert!(s.is_banned(addr(3).ip()));
        assert!(!s.is_banned(other.ip()));
    }

    #[test]
    fn digests_of_hashes_each_16_kib_block() {
        let piece: Vec<u8> = (0..40 * 1024u32).map(|i| (i % 251) as u8).collect();
        let sha1 = |bytes: &[u8]| {
            let mut h = Sha1::new();
            h.update(bytes);
            h.finish()
        };
        assert_eq!(
            digests_of(&piece),
            vec![
                sha1(&piece[..16384]),
                sha1(&piece[16384..32768]),
                sha1(&piece[32768..])
            ]
        );
        assert!(digests_of(&[]).is_empty());
    }
}
