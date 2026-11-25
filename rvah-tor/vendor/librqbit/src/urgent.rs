//! One block scheduler for the read-ahead, in playback order.
//!
//! Every piece from the read position to the end of the read-ahead is fetched
//! block by block, earliest first. Three rules decide who is asked for what:
//!
//! * **By speed.** Each peer's speed is measured, and a peer holds requests
//!   worth at most a few seconds of it. Fast tunnels carry the load, they are
//!   the ones that get the earliest blocks, and a slow or dead peer never
//!   holds more than a few.
//! * **No copies up front.** A block is asked for again, on another tunnel,
//!   only when its request is late, and only within a budget.
//! * **Shared.** The first pieces (the near zone) are spread over several
//!   tunnels, so no piece the player needs next waits on one circuit.
use crate::{tunnels::TunnelId, type_aliases::PeerHandle};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::{Duration, Instant},
};

const BLOCK: f64 = 16384.0;
/// A peer may hold requests worth this many seconds of its own speed.
const QUEUE_S: f64 = 3.0;
/// The same for near-zone blocks while starving, and for taking a repeat.
const QUICK_QUEUE_S: f64 = 1.5;
/// Blocks a peer of unknown speed may hold, to show what it can do.
const UNKNOWN_DEPTH: usize = 2;
/// A speed sample needs this much time with requests outstanding, or this
/// many bytes.
const SAMPLE_TIME: Duration = Duration::from_millis(250);
const SAMPLE_BYTES: u64 = 16 * 16384;
/// Repeats are paid for from a budget that first requests fill.
const BUDGET_START: f64 = 16.0;
/// How long the first tunnels on a near piece leave room for others to join
/// in before the fastest take what is left.
const SHARE_WAIT: Duration = Duration::from_millis(250);
/// A copy that lost a race is still recognised for this long after it was
/// cancelled, so that it is counted as such when it arrives.
const REMEMBER_LOSERS: Duration = Duration::from_secs(30);
/// After a peer chokes us, what it had already sent may still arrive for
/// this long; then the rest of what it was asked for counts as dropped.
const CHOKE_GRACE: Duration = Duration::from_secs(1);
/// How often late blocks are looked for when the last look found none.
const SCAN_EVERY: Duration = Duration::from_millis(50);

/// How close the player is to running dry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Urgency {
    /// Ten seconds or more in hand.
    #[default]
    Calm,
    /// Under ten seconds.
    Short,
    /// Under four seconds.
    Starving,
}
impl Urgency {
    /// A peer is late after this many times its usual gap between blocks.
    fn late_multiple(self) -> f64 {
        match self {
            Urgency::Calm => 4.0,
            Urgency::Short => 3.0,
            Urgency::Starving => 2.0,
        }
    }
    /// But never sooner than this.
    fn late_floor(self) -> Duration {
        Duration::from_millis(match self {
            Urgency::Calm => 1000,
            Urgency::Short => 500,
            Urgency::Starving => 300,
        })
    }
    /// A peer whose speed is not known yet is late after this.
    fn late_unknown(self) -> Duration {
        Duration::from_millis(match self {
            Urgency::Calm => 2000,
            Urgency::Short => 1500,
            Urgency::Starving => 1000,
        })
    }
    /// The most requests one block may have outstanding.
    fn copies(self) -> usize {
        match self {
            Urgency::Starving => 3,
            _ => 2,
        }
    }
    /// The most repeats that can be saved up, so that the blocks of a fast
    /// peer that dies can be asked again at once when it matters.
    fn budget_cap(self) -> f64 {
        match self {
            Urgency::Calm => 64.0,
            Urgency::Short => 128.0,
            Urgency::Starving => 256.0,
        }
    }
    /// Repeats allowed per first request.
    fn budget_share(self) -> f64 {
        match self {
            Urgency::Calm => 0.10,
            Urgency::Short => 0.25,
            Urgency::Starving => 0.50,
        }
    }
}

#[derive(Clone, Debug)]
pub struct UrgentConfig {
    /// The read-ahead, in playback order.
    pub pieces: Vec<u32>,
    /// How many leading pieces are the near zone.
    pub near: usize,
    /// How many trailing pieces are spare work, fetched for a cache and not
    /// for the player: asked for last, only while the stream is calm, only of
    /// peers with a short queue, repeated only when lost and never raced.
    pub spare: usize,
    pub urgency: Urgency,
    /// A near-zone piece is shared across this many tunnels.
    pub min_tunnels: u8,
    /// A request this old, or a peer silent for this long, is given up on.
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
    /// Blocks asked for again while a first request was still alive.
    pub raced_blocks: u64,
    /// Requests given up on because their peer had been silent for the timeout.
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
/// A request that was cancelled and whose answer may still arrive.
struct Retired {
    size: u32,
    /// Another copy of the block won, as opposed to the window moving on.
    lost_race: bool,
    at: Instant,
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
    /// Every block before this one is held or has been asked for.
    first_free: usize,
}
/// A peer's measured speed, counted only while it has requests outstanding.
#[derive(Default)]
struct Speed {
    bytes_per_s: f64,
    known: bool,
    /// The sample being collected.
    bytes: u64,
    busy: Duration,
    /// The last moment the busy clock was read; `None` while nothing is
    /// outstanding.
    busy_since: Option<Instant>,
    last_arrival: Option<Instant>,
    /// When the peer choked us, while it does.
    choked_at: Option<Instant>,
}
impl Speed {
    fn note(&mut self, bytes: u32, still_busy: bool, now: Instant) {
        // Bytes count only against time the clock was running for: a block
        // that arrives with no clock started tells nothing about speed.
        if let Some(since) = self.busy_since {
            self.busy += now.saturating_duration_since(since);
            self.bytes += u64::from(bytes);
        }
        self.last_arrival = Some(now);
        self.busy_since = still_busy.then_some(now);
        if self.bytes > 0 && (self.busy >= SAMPLE_TIME || self.bytes >= SAMPLE_BYTES) {
            let sample = self.bytes as f64 / self.busy.as_secs_f64().max(0.001);
            self.bytes_per_s = if self.known {
                0.7 * self.bytes_per_s + 0.3 * sample
            } else {
                sample
            };
            self.known = true;
            self.bytes = 0;
            self.busy = Duration::ZERO;
        }
    }
    /// The speed to plan with: a peer that has gone silent with requests
    /// outstanding counts for less the longer it stays silent.
    fn current(&self, now: Instant) -> Option<f64> {
        if !self.known {
            return None;
        }
        if let Some(since) = self.busy_since {
            let silent = now.saturating_duration_since(since).as_secs_f64();
            if silent > 1.0 {
                return Some(self.bytes_per_s / silent);
            }
        }
        Some(self.bytes_per_s)
    }
}
/// What an asking peer has room for.
struct Room {
    /// It may take near-zone blocks.
    near: bool,
    /// It is known to be fast enough, and free enough, to take a repeat.
    quick: bool,
}
pub(crate) struct Urgent {
    cfg: UrgentConfig,
    pieces: BTreeMap<u32, Piece>,
    retired: HashMap<(PeerHandle, BlockKey), Retired>,
    stats: UrgentStats,
    speeds: HashMap<PeerHandle, Speed>,
    budget: f64,
    /// Every piece before this index of `cfg.pieces` has no free block.
    first_open: usize,
    /// When to look again for late requests, and for old ones to race.
    next_scan: Option<Instant>,
    next_race: Option<Instant>,
}
impl Default for Urgent {
    fn default() -> Self {
        Self::new(
            UrgentConfig {
                pieces: Vec::new(),
                near: 0,
                spare: 0,
                urgency: Urgency::Calm,
                min_tunnels: 1,
                block_timeout: Duration::from_secs(5),
            },
            BTreeMap::new(),
        )
    }
}
impl Urgent {
    /// `sizes` gives each piece's block sizes; a piece already held is given
    /// no blocks.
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
                        first_free: 0,
                    },
                )
            })
            .collect();
        Self {
            cfg,
            pieces,
            retired: HashMap::new(),
            stats: UrgentStats::default(),
            speeds: HashMap::new(),
            budget: BUDGET_START,
            first_open: 0,
            next_scan: None,
            next_race: None,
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
    /// Nothing is scheduled.
    pub fn is_empty(&self) -> bool {
        self.cfg.pieces.is_empty()
    }
    pub fn ids(&self) -> Vec<u32> {
        self.cfg.pieces.clone()
    }
    #[cfg(test)]
    pub fn near(&self) -> usize {
        self.cfg.near
    }
    #[cfg(test)]
    pub fn spare(&self) -> usize {
        self.cfg.spare
    }
    /// The index in `cfg.pieces` at which spare work begins.
    fn spare_from(&self) -> usize {
        self.cfg.pieces.len().saturating_sub(self.cfg.spare)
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
    /// The piece is already held: nothing of it is asked for. A later
    /// `hash_failed` makes it wanted again.
    pub fn mark_held(&mut self, id: u32) {
        if let Some(p) = self.pieces.get_mut(&id) {
            for b in &mut p.blocks {
                if b.attempts.is_empty() {
                    b.have = true;
                }
            }
        }
    }
    /// The peer's measured speed in bytes per second, once it is known.
    #[cfg(test)]
    pub fn peer_speed(&self, peer: PeerHandle) -> Option<f64> {
        self.speeds
            .get(&peer)
            .filter(|s| s.known)
            .map(|s| s.bytes_per_s)
    }
    /// Every block received from `peer`, asked for here or not.
    /// `inflight_after` is how many requests it still has outstanding.
    pub fn note_arrival(&mut self, peer: PeerHandle, bytes: u32, inflight_after: usize, now: Instant) {
        self.speeds
            .entry(peer)
            .or_default()
            .note(bytes, inflight_after > 0, now);
    }
    pub fn replace(
        &mut self,
        cfg: UrgentConfig,
        sizes: BTreeMap<u32, Vec<u32>>,
        now: Instant,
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
                        let gone = Retired {
                            size: b.size,
                            lost_race: false,
                            at: now,
                        };
                        self.retired.insert((peer, key), gone);
                        cancel.push((peer, key));
                    }
                }
            }
        }
        self.cfg = next.cfg;
        self.pieces = next.pieces;
        self.first_open = 0;
        self.next_scan = None;
        self.next_race = None;
        // Peer bookkeeping still recognizes late cancelled replies. Keep this
        // detailed table bounded by the current window and a short memory of
        // lost races, not by the film's length.
        self.retired.retain(|(_, key), r| {
            self.pieces.contains_key(&key.piece)
                || (r.lost_race && now.saturating_duration_since(r.at) < REMEMBER_LOSERS)
        });
        cancel
    }
    pub fn retain(
        &mut self,
        keep: impl Fn(u32) -> bool,
        now: Instant,
    ) -> Vec<(PeerHandle, BlockKey)> {
        let near = self
            .cfg
            .pieces
            .iter()
            .take(self.cfg.near)
            .filter(|p| keep(**p))
            .count();
        let spare = self
            .cfg
            .pieces
            .iter()
            .skip(self.spare_from())
            .filter(|p| keep(**p))
            .count();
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
                near,
                spare,
                ..self.cfg.clone()
            },
            sizes,
            now,
        )
    }

    /// The next block `peer` should ask for, if it has room for one.
    /// `inflight` is every request it has outstanding, of any kind;
    /// `available` is how many tunnels have live peers.
    ///
    /// In order: a request that is lost or late is asked again; then the
    /// first block nobody has been asked for; and when a stream that is
    /// short has nothing left to ask for, requests that are merely old are
    /// raced. A stream that is short works on the near zone alone.
    pub fn next_block(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: impl Fn(u32) -> bool,
        available: usize,
        inflight: usize,
        now: Instant,
    ) -> Option<BlockKey> {
        if self.cfg.pieces.is_empty() {
            return None;
        }
        let room = self.admit(peer, inflight, now)?;
        if self.next_scan.is_none_or(|at| now >= at) {
            match self.find_repeat(peer, tunnel, &has, available, room.quick, false, now) {
                Some((id, block, lost)) => {
                    return self.take_repeat(peer, tunnel, id, block, lost, now);
                }
                None => self.next_scan = Some(now + SCAN_EVERY),
            }
        }
        if let Some(key) = self.take_first(peer, tunnel, &has, available, &room, now) {
            return Some(key);
        }
        if self.cfg.urgency != Urgency::Calm
            && room.quick
            && self.next_race.is_none_or(|at| now >= at)
        {
            match self.find_repeat(peer, tunnel, &has, available, true, true, now) {
                Some((id, block, _)) => {
                    return self.take_repeat(peer, tunnel, id, block, false, now);
                }
                None => self.next_race = Some(now + SCAN_EVERY),
            }
        }
        None
    }

    /// Whether `peer` may be asked for one more block: what it already holds,
    /// plus this one, must be something it delivers soon.
    fn admit(&mut self, peer: PeerHandle, inflight: usize, now: Instant) -> Option<Room> {
        let starving = self.cfg.urgency == Urgency::Starving;
        let speed = self.speeds.entry(peer).or_default();
        if inflight == 0 {
            // Idle time is not its fault: the clock restarts with the request.
            speed.busy_since = None;
            return Some(Room {
                near: true,
                quick: speed.known,
            });
        }
        let Some(bytes_per_s) = speed.current(now) else {
            return (inflight < UNKNOWN_DEPTH).then_some(Room {
                near: true,
                quick: false,
            });
        };
        let queue_s = (inflight + 1) as f64 * BLOCK / bytes_per_s.max(1.0);
        (queue_s <= QUEUE_S).then_some(Room {
            near: !starving || queue_s <= QUICK_QUEUE_S,
            quick: queue_s <= QUICK_QUEUE_S,
        })
    }

    /// A peer that sent a bad block of this piece is passed over for a while,
    /// as long as others can do the work.
    fn avoids(&self, p: &Piece, peer: PeerHandle, available: usize, now: Instant) -> bool {
        p.bad.contains(&peer)
            && available > p.bad.len()
            && p.started
                .is_some_and(|s| now.saturating_duration_since(s) < self.cfg.block_timeout)
    }

    /// How long `peer` has been silent since it was asked at `since`.
    fn silent(&self, peer: PeerHandle, since: Instant, now: Instant) -> Duration {
        let last = self.speeds.get(&peer).and_then(|s| s.last_arrival);
        now.saturating_duration_since(last.map_or(since, |last| last.max(since)))
    }

    /// Whether `peer` choked us long enough ago that what it was asked for
    /// and has not sent is gone: a choking peer drops its pending requests.
    fn dropped(&self, peer: PeerHandle, now: Instant) -> bool {
        self.speeds
            .get(&peer)
            .and_then(|s| s.choked_at)
            .is_some_and(|at| now.saturating_duration_since(at) >= CHOKE_GRACE)
    }

    /// The silence after which a request to `peer` counts as late.
    fn late_after(&self, peer: PeerHandle) -> Duration {
        let urgency = self.cfg.urgency;
        let limit = match self.speeds.get(&peer).filter(|s| s.known) {
            Some(speed) => {
                Duration::from_secs_f64(urgency.late_multiple() * BLOCK / speed.bytes_per_s.max(1.0))
                    .max(urgency.late_floor())
            }
            None => urgency.late_unknown(),
        };
        limit.min(self.cfg.block_timeout)
    }

    /// A block to ask for again: its piece, its index, and whether its first
    /// request is lost (its peers silent for the whole timeout), which costs
    /// no budget.
    ///
    /// Without `racing`, only requests that are lost or late: a near block
    /// whose peer has gone quiet, a far block whose request is as old as the
    /// timeout. With `racing`, requests that are merely old although their
    /// peer still delivers: every near block while starving, and while short
    /// the blocks of the piece the player is waiting for.
    #[allow(clippy::too_many_arguments)]
    fn find_repeat(
        &self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: &impl Fn(u32) -> bool,
        available: usize,
        quick: bool,
        racing: bool,
        now: Instant,
    ) -> Option<(u32, usize, bool)> {
        let timeout = self.cfg.block_timeout;
        let urgency = self.cfg.urgency;
        let spare_from = self.spare_from();
        let mut first_missing = true;
        for (idx, &id) in self.cfg.pieces.iter().enumerate() {
            let near = idx < self.cfg.near;
            // A stream that is short works on the near zone alone.
            if !near && urgency != Urgency::Calm {
                break;
            }
            let Some(p) = self.pieces.get(&id) else {
                continue;
            };
            if !p.blocks.iter().any(|b| !b.have) {
                continue;
            }
            // The piece the player is waiting for, once all of it is asked for.
            let waited_for = std::mem::replace(&mut first_missing, false)
                && p.blocks.iter().all(|b| b.have || !b.attempts.is_empty());
            if racing && !(urgency == Urgency::Starving || waited_for) {
                continue;
            }
            if !has(id) || self.avoids(p, peer, available, now) {
                continue;
            }
            for (block, b) in p.blocks.iter().enumerate() {
                if b.have || b.attempts.is_empty() || b.attempts.contains_key(&peer) {
                    continue;
                }
                let same_tunnel = b.attempts.values().any(|a| a.tunnel == tunnel);
                let (mut lost, mut late, mut overdue, mut old) = (true, true, true, true);
                for (other, attempt) in &b.attempts {
                    let age = now.saturating_duration_since(attempt.since);
                    let silent = self.silent(*other, attempt.since, now);
                    lost &= silent >= timeout || self.dropped(*other, now);
                    overdue &= age >= timeout;
                    late &= age >= timeout || silent >= self.late_after(*other);
                    old &= age >= urgency.late_floor();
                }
                // With one tunnel there is no other circuit to try.
                if !racing && lost && (!same_tunnel || available < 2) {
                    return Some((id, block, true));
                }
                if same_tunnel || !quick || self.budget < 1.0 {
                    continue;
                }
                let wanted = match (racing, near) {
                    (true, _) => old && b.attempts.len() < urgency.copies(),
                    (false, true) => late && b.attempts.len() < urgency.copies(),
                    // Spare work is asked again only when it is lost.
                    (false, false) => idx < spare_from && overdue && b.attempts.len() < 2,
                };
                if wanted {
                    return Some((id, block, false));
                }
            }
        }
        None
    }

    fn take_repeat(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        id: u32,
        block: usize,
        lost: bool,
        now: Instant,
    ) -> Option<BlockKey> {
        let p = self.pieces.get_mut(&id)?;
        let b = p.blocks.get_mut(block)?;
        if lost {
            self.stats.timed_out_blocks = self.stats.timed_out_blocks.saturating_add(1);
        } else {
            self.budget -= 1.0;
            if !b.raced {
                self.stats.raced_blocks = self.stats.raced_blocks.saturating_add(1);
                b.raced = true;
            }
        }
        b.attempts.insert(peer, Attempt { tunnel, since: now });
        p.used.insert(tunnel);
        let key = BlockKey {
            piece: id,
            block: u32::try_from(block).expect("piece block index fits the protocol"),
        };
        self.asked(peer, key, now);
        Some(key)
    }

    /// The first block nobody has been asked for, in playback order.
    fn take_first(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: &impl Fn(u32) -> bool,
        available: usize,
        room: &Room,
        now: Instant,
    ) -> Option<BlockKey> {
        let timeout = self.cfg.block_timeout;
        let spare_from = self.spare_from();
        let spread = (self.cfg.min_tunnels as usize).min(available.max(1));
        let mut idx = self.first_open;
        while idx < self.cfg.pieces.len() {
            let id = self.cfg.pieces[idx];
            let near = idx < self.cfg.near;
            // A stream that is short works on the near zone alone: what it
            // has goes to the pieces the player needs next.
            if !near && self.cfg.urgency != Urgency::Calm {
                break;
            }
            // Spare work goes only to a peer that keeps room for the player.
            let spare = idx >= spare_from;
            if spare && !room.quick {
                break;
            }
            idx += 1;
            let Some(p) = self.pieces.get_mut(&id) else {
                continue;
            };
            while p
                .blocks
                .get(p.first_free)
                .is_some_and(|b| b.have || !b.attempts.is_empty())
            {
                p.first_free += 1;
            }
            if p.first_free == p.blocks.len() {
                if idx - 1 == self.first_open {
                    self.first_open = idx;
                }
                continue;
            }
            if (near && !room.near) || !has(id) {
                continue;
            }
            let age = p.started.map(|s| now.saturating_duration_since(s));
            if p.bad.contains(&peer) && available > p.bad.len() && age.is_some_and(|a| a < timeout)
            {
                continue;
            }
            // Shared across tunnels: until enough of them have taken part, no
            // tunnel takes more than its share of a near piece. It moves on to
            // the next piece instead of waiting, and after a short wait for
            // the others the fastest take what is left.
            if near
                && age.is_some_and(|a| a < SHARE_WAIT)
                && p.used.len() < spread
                && p.assigned.get(&tunnel).copied().unwrap_or(0) >= p.blocks.len().div_ceil(spread)
            {
                continue;
            }
            let block = p.first_free;
            p.first_free += 1;
            p.started.get_or_insert(now);
            p.used.insert(tunnel);
            *p.assigned.entry(tunnel).or_default() += 1;
            p.blocks[block]
                .attempts
                .insert(peer, Attempt { tunnel, since: now });
            // Repeats are a share of what the player is asked for; spare
            // work does not pay for them.
            if !spare {
                let urgency = self.cfg.urgency;
                self.budget = (self.budget + urgency.budget_share())
                    .min(urgency.budget_cap().max(self.budget));
            }
            let key = BlockKey {
                piece: id,
                block: u32::try_from(block).expect("piece block index fits the protocol"),
            };
            self.asked(peer, key, now);
            return Some(key);
        }
        None
    }

    /// `peer` has just been asked for `key`.
    fn asked(&mut self, peer: PeerHandle, key: BlockKey, now: Instant) {
        self.retired.remove(&(peer, key));
        self.speeds
            .entry(peer)
            .or_default()
            .busy_since
            .get_or_insert(now);
    }

    pub fn arrive(&mut self, peer: PeerHandle, key: BlockKey, size: u32, now: Instant) -> Arrival {
        if let Some(expected) = self.retired.remove(&(peer, key)) {
            if size == expected.size {
                let cause = if expected.lost_race {
                    &mut self.stats.lost_race_bytes
                } else {
                    &mut self.stats.cancelled_bytes
                };
                *cause = cause.saturating_add(size as u64);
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
            let loser = Retired {
                size,
                lost_race: true,
                at: now,
            };
            self.retired.insert((peer, key), loser);
        }
        Arrival::Keep(cancel)
    }
    /// Takes back everything `peer` was asked for and has not delivered.
    fn give_back(&mut self, peer: PeerHandle) {
        for p in self.pieces.values_mut() {
            for b in &mut p.blocks {
                if b.attempts.remove(&peer).is_some() {
                    p.first_free = 0;
                }
            }
        }
        self.first_open = 0;
    }
    /// The peer is gone.
    pub fn forget_peer(&mut self, peer: PeerHandle) {
        self.give_back(peer);
        self.retired.retain(|(p, _), _| *p != peer);
        self.speeds.remove(&peer);
    }
    /// The peer choked us. It drops what it has not answered, but blocks it
    /// had already sent may still be on their way: its requests stay open for
    /// a moment, and then count as lost and go to others.
    pub fn choked(&mut self, peer: PeerHandle, now: Instant) {
        self.speeds.entry(peer).or_default().choked_at = Some(now);
        self.next_scan = None;
    }
    /// The peer serves us again. Nothing it was asked before is still
    /// expected of it.
    pub fn unchoked(&mut self, peer: PeerHandle) {
        self.give_back(peer);
        if let Some(speed) = self.speeds.get_mut(&peer) {
            speed.choked_at = None;
            speed.busy_since = None;
        }
    }
    pub fn hash_failed(&mut self, id: u32) {
        if let Some(p) = self.pieces.get_mut(&id) {
            p.generation = p.generation.wrapping_add(1);
            p.used.clear();
            p.assigned.clear();
            let now = Instant::now();
            p.started = Some(now);
            p.first_free = 0;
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
                        Retired {
                            size: b.size,
                            lost_race: false,
                            at: now,
                        },
                    );
                }
                b.have = false;
                b.raced = false;
            }
            self.first_open = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Urgency::{Calm, Short, Starving};

    const MIB: u32 = 1 << 20;
    fn peer(n: u16) -> PeerHandle {
        (std::net::Ipv4Addr::LOCALHOST, n).into()
    }
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
    fn cfg(pieces: &[u32], near: usize, urgency: Urgency, min_tunnels: u8) -> UrgentConfig {
        UrgentConfig {
            pieces: pieces.to_vec(),
            near,
            spare: 0,
            urgency,
            min_tunnels,
            block_timeout: Duration::from_secs(5),
        }
    }
    fn book(pieces: &[u32], near: usize, urgency: Urgency, min_tunnels: u8, blocks: usize) -> Urgent {
        Urgent::new(
            cfg(pieces, near, urgency, min_tunnels),
            pieces.iter().map(|p| (*p, vec![16384; blocks])).collect(),
        )
    }
    /// Gives `p` a known speed: one second of steady arrivals ending at `now`,
    /// with requests still outstanding.
    fn teach(u: &mut Urgent, p: u16, bytes_per_s: u32, now: Instant) {
        let start = now - Duration::from_secs(1);
        u.note_arrival(peer(p), 0, 1, start);
        for i in 1..=4 {
            u.note_arrival(peer(p), bytes_per_s / 4, 1, start + ms(250 * i));
        }
    }
    /// Asks as `p` on tunnel `t` with `inflight` requests outstanding.
    fn ask(u: &mut Urgent, p: u16, t: u32, inflight: usize, now: Instant) -> Option<BlockKey> {
        u.next_block(peer(p), TunnelId(t), |_| true, 4, inflight, now)
    }
    /// Peer 1 on tunnel 0, already fast, takes every block of the book at `now`.
    fn fast_peer_takes_all(u: &mut Urgent, blocks: usize, now: Instant) {
        teach(u, 1, 64 * MIB, now);
        for inflight in 0..blocks {
            assert!(ask(u, 1, 0, inflight, now).is_some(), "block {inflight}");
        }
        assert!(ask(u, 1, 0, blocks, now).is_none());
    }

    #[test]
    fn an_unknown_peer_gets_two_blocks_then_waits() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        assert!(ask(&mut u, 1, 0, 0, t).is_some());
        assert!(ask(&mut u, 1, 0, 1, t).is_some());
        assert!(ask(&mut u, 1, 0, 2, t).is_none());
    }
    #[test]
    fn a_fast_peer_may_queue_three_seconds_of_its_speed() {
        let mut u = book(&[7, 8, 9, 10], 4, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, MIB, t);
        assert_eq!(u.peer_speed(peer(1)), Some(f64::from(MIB)));
        // 192 blocks are three seconds at 1 MiB/s.
        assert!(ask(&mut u, 1, 0, 191, t).is_some());
        assert!(ask(&mut u, 1, 0, 192, t).is_none());
    }
    #[test]
    fn a_slow_peer_holds_few_blocks() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 16384, t);
        assert!(ask(&mut u, 1, 0, 2, t).is_some());
        assert!(ask(&mut u, 1, 0, 3, t).is_none());
    }
    #[test]
    fn a_peer_that_went_silent_gets_one_block_at_a_time() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 16384, t);
        let later = t + Duration::from_secs(60);
        assert!(ask(&mut u, 1, 0, 1, later).is_none());
        assert!(ask(&mut u, 1, 0, 0, later).is_some());
    }
    #[test]
    fn while_starving_a_near_block_needs_a_shorter_queue() {
        let t = Instant::now();
        // 16 KiB/s: one more block at inflight 1 would be two seconds of queue.
        let mut near = book(&[7], 1, Starving, 1, 64);
        teach(&mut near, 1, 16384, t);
        assert!(ask(&mut near, 1, 0, 1, t).is_none());
        let mut calm = book(&[7], 1, Calm, 1, 64);
        teach(&mut calm, 1, 16384, t);
        assert!(ask(&mut calm, 1, 0, 1, t).is_some());
    }
    #[test]
    fn nothing_is_repeated_while_the_first_request_is_on_time() {
        let mut u = book(&[7], 1, Starving, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        teach(&mut u, 2, 64 * MIB, t);
        assert!(ask(&mut u, 2, 1, 0, t + ms(100)).is_none());
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn a_quiet_peers_near_block_is_repeated_on_another_tunnel() {
        let mut u = book(&[7, 8], 1, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 8, t);
        teach(&mut u, 2, 64 * MIB, t);
        teach(&mut u, 3, 64 * MIB, t);
        assert!(ask(&mut u, 2, 1, 0, t + ms(900)).is_none());
        // The same tunnel is never asked for a copy.
        assert!(ask(&mut u, 3, 0, 0, t + ms(1100)).is_none());
        let first = BlockKey { piece: 7, block: 0 };
        assert_eq!(ask(&mut u, 2, 1, 0, t + ms(1200)), Some(first));
        assert_eq!(u.stats().raced_blocks, 1);
        assert_eq!(u.stats().timed_out_blocks, 0);
        // The far piece waits for the timeout.
        for inflight in 1..4 {
            assert_eq!(ask(&mut u, 2, 1, inflight, t + ms(1200)).unwrap().piece, 7);
        }
        assert!(ask(&mut u, 2, 1, 4, t + ms(1200)).is_none());
    }
    #[test]
    fn a_far_block_is_repeated_only_when_its_peer_has_been_silent_for_the_timeout() {
        let mut u = book(&[7], 0, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        // Peer 2 has no known speed: a lost request needs no proof of speed.
        assert!(ask(&mut u, 2, 1, 0, t + ms(4900)).is_none());
        assert!(ask(&mut u, 2, 1, 0, t + ms(5100)).is_some());
        assert_eq!(u.stats().timed_out_blocks, 1);
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn an_old_request_on_a_peer_that_still_delivers_costs_budget() {
        let mut u = book(&[7], 0, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        teach(&mut u, 2, 64 * MIB, t);
        // Peer 1 keeps delivering other things, so it is not silent.
        for i in 1..=10 {
            u.note_arrival(peer(1), 16384, 4, t + ms(500 * i));
        }
        assert!(ask(&mut u, 2, 1, 0, t + ms(4900)).is_none());
        assert!(ask(&mut u, 2, 1, 0, t + ms(5100)).is_some());
        assert_eq!(u.stats().timed_out_blocks, 0);
        assert_eq!(u.stats().raced_blocks, 1);
    }
    #[test]
    fn repeats_stop_when_the_budget_is_spent() {
        let mut u = book(&[7], 1, Calm, 1, 200);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 200, t);
        let later = t + ms(1100);
        teach(&mut u, 2, 64 * MIB, later);
        let mut repeats = 0;
        while ask(&mut u, 2, 1, repeats, later).is_some() {
            repeats += 1;
        }
        // 16 to start with and a tenth of the 200 first requests.
        assert_eq!(repeats, 36);
    }
    #[test]
    fn copies_are_two_or_three_by_urgency() {
        for (urgency, third) in [(Short, false), (Starving, true)] {
            let mut u = book(&[7], 1, urgency, 1, 1);
            let t = Instant::now();
            fast_peer_takes_all(&mut u, 1, t);
            teach(&mut u, 2, 64 * MIB, t);
            teach(&mut u, 3, 64 * MIB, t);
            assert!(ask(&mut u, 2, 1, 0, t + ms(600)).is_some());
            assert_eq!(ask(&mut u, 3, 2, 0, t + ms(1200)).is_some(), third);
        }
    }
    #[test]
    fn while_short_or_starving_only_the_near_zone_is_dealt() {
        let t = Instant::now();
        for (urgency, far) in [(Calm, true), (Short, false), (Starving, false)] {
            let mut u = book(&[7, 8], 1, urgency, 1, 4);
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            // Everything the player needs next is asked for. Only a calm
            // stream goes on to what lies further ahead.
            assert_eq!(
                ask(&mut u, 1, 0, 4, t).map(|b| b.piece),
                far.then_some(8),
                "{urgency:?}"
            );
        }
    }
    /// Peer 1 (tunnel 0) takes both near pieces at `t`, delivers the first
    /// two blocks of piece 7, and is still delivering just before `at`.
    fn two_near_pieces_half_delivered(urgency: Urgency, t: Instant, at: Instant) -> Urgent {
        let mut u = book(&[7, 8], 2, urgency, 1, 4);
        fast_peer_takes_all(&mut u, 8, t);
        teach(&mut u, 2, 64 * MIB, t);
        for block in 0..2 {
            u.note_arrival(peer(1), 16384, 7 - block as usize, t + ms(100));
            let key = BlockKey { piece: 7, block };
            assert!(matches!(
                u.arrive(peer(1), key, 16384, t),
                Arrival::Keep(_)
            ));
        }
        u.note_arrival(peer(1), 0, 6, at - ms(10));
        u
    }
    #[test]
    fn a_calm_stream_races_nothing_that_is_still_being_delivered() {
        let t = Instant::now();
        let at = t + ms(1500);
        let mut u = two_near_pieces_half_delivered(Calm, t, at);
        assert!(ask(&mut u, 2, 1, 0, at).is_none());
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn while_short_the_last_blocks_of_the_piece_the_player_waits_for_are_raced() {
        let t = Instant::now();
        // Not before the requests are half a second old.
        let mut early = two_near_pieces_half_delivered(Short, t, t + ms(400));
        assert!(ask(&mut early, 2, 1, 0, t + ms(400)).is_none());
        let at = t + ms(600);
        let mut u = two_near_pieces_half_delivered(Short, t, at);
        assert_eq!(ask(&mut u, 2, 1, 0, at), Some(BlockKey { piece: 7, block: 2 }));
        assert_eq!(ask(&mut u, 2, 1, 1, at), Some(BlockKey { piece: 7, block: 3 }));
        // The second piece is not the one the player waits for.
        assert!(ask(&mut u, 2, 1, 2, at).is_none());
        assert_eq!(u.stats().raced_blocks, 2);
    }
    #[test]
    fn while_starving_every_old_near_request_is_raced_in_playback_order() {
        let t = Instant::now();
        let at = t + ms(400);
        let mut u = two_near_pieces_half_delivered(Starving, t, at);
        let got: Vec<_> = (0..6).map(|n| ask(&mut u, 2, 1, n, at).unwrap()).collect();
        assert_eq!(
            got.iter().map(|b| (b.piece, b.block)).collect::<Vec<_>>(),
            [(7, 2), (7, 3), (8, 0), (8, 1), (8, 2), (8, 3)]
        );
        assert!(ask(&mut u, 2, 1, 6, at).is_none());
    }
    #[test]
    fn an_old_near_request_is_raced_only_when_nothing_is_left_to_ask_for() {
        let t = Instant::now();
        let mut u = book(&[7], 1, Starving, 1, 4);
        teach(&mut u, 1, 64 * MIB, t);
        teach(&mut u, 2, 64 * MIB, t);
        ask(&mut u, 1, 0, 0, t).unwrap();
        ask(&mut u, 1, 0, 1, t).unwrap();
        let at = t + ms(400);
        // Peer 1 is still delivering, so its two requests are old, not late.
        u.note_arrival(peer(1), 0, 2, at - ms(10));
        // Two blocks have not been asked for at all: those come first.
        assert_eq!(ask(&mut u, 2, 1, 0, at), Some(BlockKey { piece: 7, block: 2 }));
        assert_eq!(ask(&mut u, 2, 1, 1, at), Some(BlockKey { piece: 7, block: 3 }));
        assert_eq!(u.stats().raced_blocks, 0);
        assert_eq!(ask(&mut u, 2, 1, 2, at), Some(BlockKey { piece: 7, block: 0 }));
        assert_eq!(u.stats().raced_blocks, 1);
    }
    #[test]
    fn a_tunnel_at_its_quarter_moves_to_the_next_piece() {
        let mut u = book(&[7, 8], 2, Calm, 4, 64);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..16 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        assert_eq!(ask(&mut u, 1, 0, 16, t).unwrap().piece, 8);
        // A quarter of a second on, nobody else has come: it takes the rest.
        let later = t + ms(300);
        u.note_arrival(peer(1), 16384, 17, later);
        assert_eq!(
            ask(&mut u, 1, 0, 17, later),
            Some(BlockKey { piece: 7, block: 16 })
        );
    }
    #[test]
    fn far_pieces_have_no_quarter_rule() {
        let mut u = book(&[7, 8], 0, Calm, 4, 64);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..64 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        assert_eq!(ask(&mut u, 1, 0, 64, t).unwrap().piece, 8);
    }
    #[test]
    fn blocks_of_one_piece_are_dealt_to_different_tunnels() {
        let mut u = book(&[7], 1, Calm, 4, 64);
        let t = Instant::now();
        let got: Vec<_> = (0..4)
            .map(|n| ask(&mut u, n + 1, u32::from(n), 0, t).unwrap())
            .collect();
        assert!(got.iter().all(|b| b.piece == 7));
        assert_eq!(got.iter().map(|b| b.block).collect::<HashSet<_>>().len(), 4);
    }
    #[test]
    fn the_first_arrival_wins_and_the_rest_are_cancelled_and_counted_by_cause() {
        let mut u = book(&[7], 1, Starving, 1, 1);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 1, t);
        teach(&mut u, 2, 64 * MIB, t);
        let b = ask(&mut u, 2, 1, 0, t + ms(400)).unwrap();
        assert_eq!(u.arrive(peer(2), b, 16384, t), Arrival::Keep(vec![peer(1)]));
        assert_eq!(u.arrive(peer(1), b, 16384, t), Arrival::Duplicate);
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
    fn a_lost_peer_returns_its_blocks_and_its_speed_is_forgotten() {
        let mut u = book(&[7], 1, Calm, 1, 10);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 10, t);
        u.forget_peer(peer(1));
        assert_eq!(u.peer_speed(peer(1)), None);
        teach(&mut u, 2, 64 * MIB, t);
        for inflight in 0..10 {
            assert!(ask(&mut u, 2, 1, inflight, t).is_some());
        }
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn a_choking_peers_blocks_go_to_others_after_a_second_and_a_late_answer_still_counts() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        u.choked(peer(1), t);
        // What it had already sent may still arrive, and is kept.
        assert!(ask(&mut u, 2, 1, 0, t + ms(500)).is_none());
        let first = BlockKey { piece: 7, block: 0 };
        assert!(matches!(
            u.arrive(peer(1), first, 16384, t + ms(600)),
            Arrival::Keep(_)
        ));
        // A second on, the rest is known to be dropped: anyone on another
        // tunnel may be asked, and it costs no budget.
        assert_eq!(
            ask(&mut u, 2, 1, 0, t + ms(1100)),
            Some(BlockKey { piece: 7, block: 1 })
        );
        assert_eq!(u.stats().timed_out_blocks, 1);
        assert_eq!(u.stats().raced_blocks, 0);
        assert!(u.peer_speed(peer(1)).is_some());
    }
    #[test]
    fn a_peer_that_unchokes_starts_clean() {
        let mut u = book(&[7], 1, Calm, 1, 10);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 10, t);
        u.choked(peer(1), t);
        u.unchoked(peer(1));
        // What it was asked before is gone on its side: nothing of it is
        // still expected, and every block is free to be asked for again.
        assert!(!u.knows(peer(1), BlockKey { piece: 7, block: 0 }));
        for inflight in 0..10 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some());
        }
        assert_eq!(u.stats().timed_out_blocks, 0);
    }
    #[test]
    fn a_failed_hash_makes_every_block_available_again() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..64 {
            let b = ask(&mut u, 1, 0, inflight, t).unwrap();
            assert!(matches!(u.arrive(peer(1), b, 16384, t), Arrival::Keep(_)));
        }
        u.hash_failed(7);
        teach(&mut u, 2, 64 * MIB, t);
        for inflight in 0..64 {
            assert!(ask(&mut u, 2, 1, inflight, t).is_some());
        }
    }
    #[test]
    fn the_earliest_piece_is_served_first() {
        let mut u = book(&[7, 8], 0, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..64 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        assert_eq!(ask(&mut u, 1, 0, 64, t).unwrap().piece, 8);
    }
    #[test]
    fn a_piece_already_held_is_skipped() {
        let mut u = book(&[7, 8], 2, Calm, 1, 4);
        u.mark_held(7);
        assert_eq!(ask(&mut u, 1, 0, 0, Instant::now()).unwrap().piece, 8);
        // Thrown away later, it is wanted again.
        u.hash_failed(7);
        assert_eq!(ask(&mut u, 1, 0, 1, Instant::now()).unwrap().piece, 7);
    }
    #[test]
    fn cancellation_history_is_bounded() {
        let mut u = book(&[0], 1, Starving, 1, 2);
        let mut t = Instant::now();
        for piece in 1..200 {
            t += Duration::from_secs(1);
            u.replace(
                cfg(&[piece], 1, Starving, 1),
                BTreeMap::from([(piece, vec![16384; 2])]),
                t,
            );
            teach(&mut u, 1, 64 * MIB, t);
            teach(&mut u, 2, 64 * MIB, t);
            let first = ask(&mut u, 1, 0, 0, t).unwrap();
            ask(&mut u, 1, 0, 1, t).unwrap();
            t += ms(400);
            // The copy wins; the answer to the first request never comes.
            assert_eq!(ask(&mut u, 2, 1, 0, t), Some(first));
            assert!(matches!(
                u.arrive(peer(2), first, 16384, t),
                Arrival::Keep(_)
            ));
            assert!(
                u.retired.len() <= 30,
                "old cancelled requests accumulated: {}",
                u.retired.len()
            );
        }
    }
    #[test]
    fn a_copy_that_lost_is_counted_as_such_after_the_window_moved_on() {
        let mut u = book(&[7], 1, Starving, 1, 1);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 1, t);
        teach(&mut u, 2, 64 * MIB, t);
        let b = ask(&mut u, 2, 1, 0, t + ms(400)).unwrap();
        assert!(matches!(
            u.arrive(peer(2), b, 16384, t + ms(401)),
            Arrival::Keep(_)
        ));
        u.replace(cfg(&[], 0, Calm, 1), BTreeMap::new(), t + ms(500));
        assert!(u.knows(peer(1), b));
        assert_eq!(u.arrive(peer(1), b, 16384, t + ms(600)), Arrival::Duplicate);
        let s = u.stats();
        assert_eq!((s.lost_race_bytes, s.cancelled_bytes), (16384, 0));
    }
    #[test]
    fn a_request_cancelled_by_a_window_move_is_forgotten_at_once() {
        let mut u = book(&[7], 1, Calm, 1, 1);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 1, t);
        let cancelled = u.replace(cfg(&[], 0, Calm, 1), BTreeMap::new(), t);
        let key = BlockKey { piece: 7, block: 0 };
        assert_eq!(cancelled, vec![(peer(1), key)]);
        assert!(!u.knows(peer(1), key));
    }
    /// `[7]` is the read-ahead and `[8, 9]` is spare work for the cache.
    fn with_spare(urgency: Urgency, blocks: usize) -> Urgent {
        let pieces = [7, 8, 9];
        Urgent::new(
            UrgentConfig {
                spare: 2,
                ..cfg(&pieces, 1, urgency, 1)
            },
            pieces.iter().map(|p| (*p, vec![16384; blocks])).collect(),
        )
    }
    #[test]
    fn spare_pieces_come_after_the_read_ahead_and_only_while_the_stream_is_calm() {
        let t = Instant::now();
        for (urgency, spare) in [(Calm, true), (Short, false), (Starving, false)] {
            let mut u = with_spare(urgency, 4);
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            assert_eq!(
                ask(&mut u, 1, 0, 4, t).map(|b| b.piece),
                spare.then_some(8),
                "{urgency:?}"
            );
        }
    }
    #[test]
    fn spare_pieces_are_given_only_to_a_peer_with_a_short_queue() {
        let t = Instant::now();
        let mut u = with_spare(Calm, 4);
        // 16 KiB/s: with one request out, one more makes two seconds of
        // queue. That is fine for the read-ahead, too long for spare work.
        teach(&mut u, 1, 16384, t);
        assert_eq!(ask(&mut u, 1, 0, 1, t).unwrap().piece, 7);
        for _ in 0..3 {
            ask(&mut u, 2, 1, 0, t).unwrap();
        }
        assert!(ask(&mut u, 1, 0, 1, t).is_none());
        assert_eq!(ask(&mut u, 1, 0, 0, t).unwrap().piece, 8);
    }
    #[test]
    fn spare_requests_are_repeated_only_when_lost_and_never_raced() {
        let t = Instant::now();
        let mut u = with_spare(Calm, 1);
        teach(&mut u, 1, 64 * MIB, t);
        teach(&mut u, 2, 64 * MIB, t);
        for inflight in 0..3 {
            ask(&mut u, 1, 0, inflight, t).unwrap();
        }
        assert!(matches!(
            u.arrive(peer(1), BlockKey { piece: 7, block: 0 }, 16384, t),
            Arrival::Keep(_)
        ));
        // Peer 1 still delivers other things: its spare requests are old
        // after five seconds, but nobody races or repeats them.
        for i in 1..=10 {
            u.note_arrival(peer(1), 16384, 2, t + ms(500 * i));
        }
        assert!(ask(&mut u, 2, 1, 0, t + ms(5100)).is_none());
        assert_eq!(u.stats().raced_blocks, 0);
        // Silent for the whole timeout, they are lost and asked again.
        assert_eq!(
            ask(&mut u, 2, 1, 0, t + ms(10_200)),
            Some(BlockKey { piece: 8, block: 0 })
        );
        assert_eq!(u.stats().timed_out_blocks, 1);
    }
    #[test]
    fn spare_requests_do_not_pay_for_repeats() {
        let t = Instant::now();
        let pieces = [7, 8];
        let mut u = Urgent::new(
            UrgentConfig {
                spare: 1,
                ..cfg(&pieces, 1, Calm, 1)
            },
            pieces.iter().map(|p| (*p, vec![16384; 200])).collect(),
        );
        fast_peer_takes_all(&mut u, 400, t);
        let later = t + ms(1100);
        teach(&mut u, 2, 64 * MIB, later);
        let mut repeats = 0;
        while ask(&mut u, 2, 1, repeats, later).is_some() {
            repeats += 1;
        }
        // 16 to start with and a tenth of the read-ahead's 200 requests;
        // the 200 spare requests add nothing.
        assert_eq!(repeats, 36);
    }
    #[test]
    fn dropping_pieces_keeps_the_near_zone_on_the_pieces_that_stay() {
        let mut u = book(&[7, 8, 9], 2, Calm, 1, 4);
        u.retain(|p| p != 7, Instant::now());
        assert_eq!(u.ids(), vec![8, 9]);
        assert_eq!(u.near(), 1);
        // And the spare pieces stay spare.
        let mut u = with_spare(Calm, 4);
        u.retain(|p| p != 8, Instant::now());
        assert_eq!(u.ids(), vec![7, 9]);
        assert_eq!((u.near(), u.spare()), (1, 1));
    }
}
