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
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};
use librqbit_core::constants::CHUNK_SIZE;
use sha1w::{ISha1, Sha1};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::IpAddr,
};

/// Failed pieces whose blocks are remembered: the oldest goes first.
pub(crate) const MAX_FAILED_PIECES: usize = 8;
/// Failed copies remembered of one piece: the oldest goes first.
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

/// The failed copies of pieces not yet fetched again and found good.
#[derive(Default)]
pub(crate) struct Suspects {
    pieces: VecDeque<(u32, Vec<Vec<Record>>)>,
}
impl Suspects {
    /// A copy of `piece` failed its check: remember its blocks.
    pub fn failed(&mut self, piece: u32, records: Vec<Record>) {
        if let Some((_, copies)) = self.pieces.iter_mut().find(|(p, _)| *p == piece) {
            copies.push(records);
            if copies.len() > MAX_COPIES {
                copies.remove(0);
            }
            return;
        }
        self.pieces.push_back((piece, vec![records]));
        if self.pieces.len() > MAX_FAILED_PIECES {
            self.pieces.pop_front();
        }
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
        s.failed(7, vec![record(0, 1, 1, 10), record(1, 9, 2, 20)]);
        assert!(s.contains(7));
        // The good copy: the second block is not what peer 2 sent.
        let named = s.passed(7, &[digest(1), digest(2)]);
        assert_eq!(named, vec![(addr(2), Some(TunnelId(20)))]);
        assert!(!s.contains(7));
    }

    #[test]
    fn a_block_that_matches_clears_its_sender() {
        let mut s = Suspects::default();
        s.failed(7, vec![record(0, 1, 1, 10), record(1, 2, 2, 20)]);
        // Both blocks were good: the failure was in blocks not recorded.
        assert!(s.passed(7, &[digest(1), digest(2)]).is_empty());
    }

    #[test]
    fn one_strike_per_sender_per_failed_copy() {
        let mut s = Suspects::default();
        s.failed(
            7,
            vec![record(0, 8, 1, 10), record(1, 9, 1, 10), record(2, 3, 2, 20)],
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
        s.failed(7, vec![record(0, 9, 1, 10), record(1, 2, 3, 30)]);
        s.failed(7, vec![record(0, 1, 3, 30), record(1, 9, 2, 20)]);
        let mut named = s.passed(7, &[digest(1), digest(2)]);
        named.sort();
        assert_eq!(
            named,
            vec![(addr(1), Some(TunnelId(10))), (addr(2), Some(TunnelId(20)))]
        );
    }

    #[test]
    fn the_ninth_failed_piece_drops_the_oldest() {
        let mut s = Suspects::default();
        for piece in 0..=MAX_FAILED_PIECES as u32 {
            s.failed(piece, vec![record(0, 9, 1, 10)]);
        }
        assert!(!s.contains(0));
        assert!(s.contains(1) && s.contains(MAX_FAILED_PIECES as u32));
        // Forgotten: nobody is named for it.
        assert!(s.passed(0, &[digest(1)]).is_empty());
    }

    #[test]
    fn a_piece_that_keeps_failing_keeps_its_latest_copies() {
        let mut s = Suspects::default();
        for copy in 0..=MAX_COPIES as u16 {
            s.failed(7, vec![record(0, 9, copy + 1, 10)]);
        }
        // The first copy's sender is forgotten; the later ones are named.
        let named = s.passed(7, &[digest(1)]);
        assert_eq!(named.len(), MAX_COPIES);
        assert!(!named.contains(&(addr(1), Some(TunnelId(10)))));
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
