//! Block scheduling for the most urgent playback pieces.
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct UrgentConfig {
    pub pieces: Vec<u32>,
    pub copies: u8,
    pub min_tunnels: u8,
    pub block_timeout: Duration,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct UrgentStats {
    /// Everything received and thrown away: `lost_race_bytes + cancelled_bytes`.
    pub duplicate_bytes: u64,
    /// Copies of a block that arrived after another copy had won.
    pub lost_race_bytes: u64,
    /// Blocks that arrived for a request cancelled when the window moved.
    pub cancelled_bytes: u64,
    pub raced_blocks: u64,
    pub timed_out_blocks: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BlockKey {
    pub piece: u32,
    pub block: u32,
}
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Arrival {
    Keep(Vec<PeerHandle>),
    Duplicate,
    Unexpected,
}
struct Attempt {
    tunnel: TunnelId,
    since: Instant,
}
struct Block {
    size: u32,
    have: bool,
    winner: Option<PeerHandle>,
    attempts: HashMap<PeerHandle, Attempt>,
    raced: bool,
}
struct Piece {
    blocks: Vec<Block>,
    started: Option<Instant>,
    used: HashSet<TunnelId>,
    assigned: HashMap<TunnelId, usize>,
    bad: HashSet<PeerHandle>,
    generation: u64,
}
pub(crate) struct Urgent {
    cfg: UrgentConfig,
    pieces: BTreeMap<u32, Piece>,
    retired: HashMap<(PeerHandle, BlockKey), u32>,
    stats: UrgentStats,
}
impl Default for Urgent {
    fn default() -> Self {
        Self::new(
            UrgentConfig {
                pieces: Vec::new(),
                copies: 1,
                min_tunnels: 1,
                block_timeout: Duration::from_secs(5),
            },
            BTreeMap::new(),
        )
    }
}
impl Urgent {
    pub fn new(cfg: UrgentConfig, sizes: BTreeMap<u32, Vec<u32>>) -> Self {
        let pieces = sizes
            .into_iter()
            .map(|(p, sizes)| {
                (
                    p,
                    Piece {
                        blocks: sizes
                            .into_iter()
                            .map(|size| Block {
                                size,
                                have: false,
                                winner: None,
                                attempts: HashMap::new(),
                                raced: false,
                            })
                            .collect(),
                        started: None,
                        used: HashSet::new(),
                        assigned: HashMap::new(),
                        bad: HashSet::new(),
                        generation: 0,
                    },
                )
            })
            .collect();
        Self {
            cfg,
            pieces,
            retired: HashMap::new(),
            stats: UrgentStats::default(),
        }
    }
    pub fn timeout(&self) -> Duration {
        self.cfg.block_timeout
    }
    pub fn outstanding(&self, peer: PeerHandle, key: BlockKey, generation: u64) -> bool {
        self.pieces.get(&key.piece).is_some_and(|p| {
            p.generation == generation
                && p.blocks
                    .get(key.block as usize)
                    .is_some_and(|b| b.attempts.contains_key(&peer))
        })
    }
    pub fn knows(&self, peer: PeerHandle, key: BlockKey) -> bool {
        self.retired.contains_key(&(peer, key))
            || self.pieces.get(&key.piece).is_some_and(|p| {
                p.blocks
                    .get(key.block as usize)
                    .is_some_and(|b| b.attempts.contains_key(&peer))
            })
    }
    pub fn contains(&self, p: u32) -> bool {
        self.pieces.contains_key(&p)
    }
    pub fn ids(&self) -> Vec<u32> {
        self.cfg.pieces.clone()
    }
    pub(crate) fn record_cancelled_bytes(&mut self, bytes: u32) {
        self.stats.cancelled_bytes = self.stats.cancelled_bytes.saturating_add(u64::from(bytes));
        self.stats.duplicate_bytes = self.stats.duplicate_bytes.saturating_add(u64::from(bytes));
    }
    pub fn stats(&self) -> UrgentStats {
        self.stats
    }
    pub fn generation(&self, p: u32) -> Option<u64> {
        self.pieces.get(&p).map(|p| p.generation)
    }
    pub fn kept_by(&self, peer: PeerHandle, key: BlockKey, generation: u64) -> bool {
        self.pieces.get(&key.piece).is_some_and(|p| {
            p.generation == generation
                && p.blocks
                    .get(key.block as usize)
                    .is_some_and(|b| b.have && b.winner == Some(peer))
        })
    }
    pub fn replace(
        &mut self,
        cfg: UrgentConfig,
        sizes: BTreeMap<u32, Vec<u32>>,
    ) -> Vec<(PeerHandle, BlockKey)> {
        let mut next = Self::new(cfg, sizes);
        let mut cancel = Vec::new();
        for (id, piece) in std::mem::take(&mut self.pieces) {
            if let std::collections::btree_map::Entry::Occupied(mut entry) = next.pieces.entry(id) {
                entry.insert(piece);
            } else {
                for (block, b) in piece.blocks.into_iter().enumerate() {
                    for (peer, _) in b.attempts {
                        let key = BlockKey {
                            piece: id,
                            block: u32::try_from(block)
                                .expect("piece block index fits the protocol"),
                        };
                        self.retired.insert((peer, key), b.size);
                        cancel.push((peer, key));
                    }
                }
            }
        }
        self.cfg = next.cfg;
        self.pieces = next.pieces;
        // Peer bookkeeping still recognizes late cancelled replies. Keep this
        // detailed table bounded by the current urgent window, not film length.
        self.retired
            .retain(|(_, key), _| self.pieces.contains_key(&key.piece));
        cancel
    }
    pub fn retain(&mut self, keep: impl Fn(u32) -> bool) -> Vec<(PeerHandle, BlockKey)> {
        let ids: Vec<_> = self
            .cfg
            .pieces
            .iter()
            .copied()
            .filter(|p| keep(*p))
            .collect();
        let sizes = ids
            .iter()
            .map(|id| (*id, self.pieces[id].blocks.iter().map(|b| b.size).collect()))
            .collect();
        self.replace(
            UrgentConfig {
                pieces: ids,
                ..self.cfg.clone()
            },
            sizes,
        )
    }
    pub fn next_block(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: impl Fn(u32) -> bool,
        available: usize,
        now: Instant,
    ) -> Option<BlockKey> {
        for &id in &self.cfg.pieces {
            if !has(id) {
                continue;
            }
            let p = self.pieces.get_mut(&id)?;
            if p.bad.contains(&peer)
                && available > p.bad.len()
                && p.started
                    .is_some_and(|s| now.saturating_duration_since(s) < self.cfg.block_timeout)
            {
                continue;
            }
            if let Some(block) = p
                .blocks
                .iter()
                .position(|b| !b.have && b.attempts.is_empty())
            {
                let spread = (self.cfg.min_tunnels as usize).min(available.max(1));
                let quota = p.blocks.len().div_ceil(spread);
                if p.used.len() < spread
                    && p.assigned.get(&tunnel).copied().unwrap_or(0) >= quota
                    && p.started
                        .is_some_and(|s| now.saturating_duration_since(s) < self.cfg.block_timeout)
                {
                    return None;
                }
                p.started.get_or_insert(now);
                p.used.insert(tunnel);
                *p.assigned.entry(tunnel).or_default() += 1;
                p.blocks[block]
                    .attempts
                    .insert(peer, Attempt { tunnel, since: now });
                let key = BlockKey {
                    piece: id,
                    block: u32::try_from(block).expect("piece block index fits the protocol"),
                };
                self.retired.remove(&(peer, key));
                return Some(key);
            }
            for (block, b) in p.blocks.iter_mut().enumerate() {
                if b.have || b.attempts.values().any(|a| a.tunnel == tunnel) {
                    continue;
                }
                // A fresh retry gets its own timeout. One old request must
                // not trigger a burst across every remaining tunnel at once.
                let timed_out = !b.attempts.is_empty()
                    && b.attempts
                        .values()
                        .all(|a| now.saturating_duration_since(a.since) >= self.cfg.block_timeout);
                if b.attempts.len() < self.cfg.copies as usize || timed_out {
                    if !b.raced {
                        self.stats.raced_blocks = self.stats.raced_blocks.saturating_add(1);
                        b.raced = true;
                    }
                    if timed_out {
                        self.stats.timed_out_blocks = self.stats.timed_out_blocks.saturating_add(1);
                    }
                    b.attempts.insert(peer, Attempt { tunnel, since: now });
                    p.used.insert(tunnel);
                    let key = BlockKey {
                        piece: id,
                        block: u32::try_from(block).expect("piece block index fits the protocol"),
                    };
                    self.retired.remove(&(peer, key));
                    return Some(key);
                }
            }
        }
        None
    }
    pub fn arrive(&mut self, peer: PeerHandle, key: BlockKey, size: u32) -> Arrival {
        if let Some(expected) = self.retired.remove(&(peer, key)) {
            if size == expected {
                self.stats.lost_race_bytes = self.stats.lost_race_bytes.saturating_add(size as u64);
                self.stats.duplicate_bytes = self.stats.duplicate_bytes.saturating_add(size as u64);
                return Arrival::Duplicate;
            }
            return Arrival::Unexpected;
        }
        let Some(p) = self.pieces.get_mut(&key.piece) else {
            return Arrival::Unexpected;
        };
        let Some(b) = p.blocks.get_mut(key.block as usize) else {
            return Arrival::Unexpected;
        };
        if b.size != size || b.attempts.remove(&peer).is_none() {
            return Arrival::Unexpected;
        }
        b.have = true;
        b.winner = Some(peer);
        let mut cancel: Vec<_> = b.attempts.drain().map(|(peer, _)| peer).collect();
        cancel.sort();
        for &peer in &cancel {
            self.retired.insert((peer, key), size);
        }
        Arrival::Keep(cancel)
    }
    pub fn forget_peer(&mut self, peer: PeerHandle) {
        for p in self.pieces.values_mut() {
            for b in &mut p.blocks {
                b.attempts.remove(&peer);
            }
        }
        self.retired.retain(|(p, _), _| *p != peer);
    }
    pub fn hash_failed(&mut self, id: u32) {
        if let Some(p) = self.pieces.get_mut(&id) {
            p.generation = p.generation.wrapping_add(1);
            p.used.clear();
            p.assigned.clear();
            p.started = Some(Instant::now());
            for (block, b) in p.blocks.iter_mut().enumerate() {
                if let Some(peer) = b.winner.take() {
                    p.bad.insert(peer);
                }
                for (peer, _) in b.attempts.drain() {
                    self.retired.insert(
                        (
                            peer,
                            BlockKey {
                                piece: id,
                                block: u32::try_from(block)
                                    .expect("piece block index fits the protocol"),
                            },
                        ),
                        b.size,
                    );
                }
                b.have = false;
                b.raced = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn peer(n: u16) -> PeerHandle {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    fn cfg(pieces: &[u32], copies: u8, min_tunnels: u8) -> UrgentConfig {
        UrgentConfig {
            pieces: pieces.to_vec(),
            copies,
            min_tunnels,
            block_timeout: Duration::from_secs(5),
        }
    }
    fn book(pieces: &[u32], copies: u8, min: u8, blocks: usize) -> Urgent {
        Urgent::new(
            cfg(pieces, copies, min),
            pieces.iter().map(|p| (*p, vec![16384; blocks])).collect(),
        )
    }
    fn next(u: &mut Urgent, p: u16, t: u32) -> Option<BlockKey> {
        u.next_block(peer(p), TunnelId(t), |_| true, 4, Instant::now())
    }
    #[test]
    fn blocks_of_one_piece_are_dealt_to_different_tunnels() {
        let mut u = book(&[7], 1, 4, 64);
        let got: Vec<_> = (0..4)
            .map(|t| next(&mut u, t + 1, t as u32).unwrap())
            .collect();
        assert!(got.iter().all(|b| b.piece == 7));
        assert_eq!(got.iter().map(|b| b.block).collect::<HashSet<_>>().len(), 4);
    }
    #[test]
    fn with_one_copy_no_block_is_asked_twice() {
        let mut u = book(&[7], 1, 1, 64);
        for _ in 0..64 {
            next(&mut u, 1, 0).unwrap();
        }
        assert!(next(&mut u, 2, 1).is_none());
    }
    #[test]
    fn with_two_copies_an_outstanding_block_is_raced_on_another_tunnel_only() {
        let mut u = book(&[7], 2, 1, 64);
        for _ in 0..64 {
            next(&mut u, 1, 0).unwrap();
        }
        assert!(next(&mut u, 2, 0).is_none());
        assert!(next(&mut u, 2, 1).is_some());
    }
    #[test]
    fn a_timed_out_block_can_be_asked_again_even_with_one_copy() {
        let mut u = book(&[7], 1, 1, 1);
        let b = next(&mut u, 1, 0).unwrap();
        let later = Instant::now() + Duration::from_secs(6);
        assert_eq!(
            u.next_block(peer(2), TunnelId(1), |_| true, 4, later),
            Some(b)
        );
        assert_eq!(u.stats().timed_out_blocks, 1);
    }
    #[test]
    fn the_first_arrival_wins_and_the_rest_are_cancelled_and_counted() {
        let mut u = book(&[7], 2, 1, 1);
        let b = next(&mut u, 1, 0).unwrap();
        assert_eq!(next(&mut u, 2, 1), Some(b));
        assert_eq!(u.arrive(peer(2), b, 16384), Arrival::Keep(vec![peer(1)]));
        assert_eq!(u.arrive(peer(1), b, 16384), Arrival::Duplicate);
        assert_eq!(u.stats().duplicate_bytes, 16384);
    }
    #[test]
    fn duplicates_are_counted_by_cause() {
        let mut u = book(&[7], 2, 1, 1);
        let b = next(&mut u, 1, 0).unwrap();
        assert_eq!(next(&mut u, 2, 1), Some(b));
        assert!(matches!(u.arrive(peer(2), b, 16384), Arrival::Keep(_)));
        assert_eq!(u.arrive(peer(1), b, 16384), Arrival::Duplicate);
        let s = u.stats();
        assert_eq!(
            (s.lost_race_bytes, s.cancelled_bytes, s.duplicate_bytes),
            (16384, 0, 16384)
        );
        u.record_cancelled_bytes(100);
        let s = u.stats();
        assert_eq!(
            (s.lost_race_bytes, s.cancelled_bytes, s.duplicate_bytes),
            (16384, 100, 16484)
        );
    }
    #[test]
    fn a_lost_peer_returns_its_blocks() {
        let mut u = book(&[7], 1, 1, 10);
        for _ in 0..10 {
            next(&mut u, 1, 0).unwrap();
        }
        u.forget_peer(peer(1));
        for _ in 0..10 {
            next(&mut u, 2, 1).unwrap();
        }
    }
    #[test]
    fn a_failed_hash_makes_every_block_available_again() {
        let mut u = book(&[7], 1, 1, 64);
        for _ in 0..64 {
            let b = next(&mut u, 1, 0).unwrap();
            assert!(matches!(u.arrive(peer(1), b, 16384), Arrival::Keep(_)));
        }
        u.hash_failed(7);
        for _ in 0..64 {
            next(&mut u, 2, 1).unwrap();
        }
    }
    #[test]
    fn the_most_urgent_piece_is_served_first() {
        let mut u = book(&[7, 8], 1, 1, 64);
        for _ in 0..64 {
            assert_eq!(next(&mut u, 1, 0).unwrap().piece, 7);
        }
        assert_eq!(next(&mut u, 1, 0).unwrap().piece, 8);
    }
    #[test]
    fn cancellation_history_is_bounded_by_the_current_window() {
        let mut u = book(&[0], 2, 1, 1);
        for piece in 1..100 {
            u.replace(cfg(&[piece], 2, 1), BTreeMap::from([(piece, vec![16384])]));
            let block = next(&mut u, 1, 0).unwrap();
            assert_eq!(next(&mut u, 2, 1), Some(block));
            assert!(matches!(u.arrive(peer(2), block, 16384), Arrival::Keep(_)));
            assert!(
                u.retired.len() <= 1,
                "old cancelled pieces accumulated: {}",
                u.retired.len()
            );
        }
    }
    #[test]
    fn a_timeout_retry_does_not_immediately_fan_out_again() {
        let mut u = book(&[7], 1, 1, 1);
        let began = Instant::now();
        let block = u
            .next_block(peer(1), TunnelId(0), |_| true, 4, began)
            .unwrap();
        let later = began + Duration::from_secs(6);
        assert_eq!(
            u.next_block(peer(2), TunnelId(1), |_| true, 4, later),
            Some(block)
        );
        assert!(
            u.next_block(peer(3), TunnelId(2), |_| true, 4, later)
                .is_none()
        );
        assert_eq!(
            u.next_block(
                peer(3),
                TunnelId(2),
                |_| true,
                4,
                later + Duration::from_secs(6)
            ),
            Some(block)
        );
    }
}
