//! One block scheduler for the read-ahead, in playback order.
//!
//! Every piece from the read position to the end of the read-ahead is fetched
//! block by block, earliest first. Three rules decide who is asked for what:
//!
//! * **By speed.** Each peer's speed is measured, and a peer holds requests
//!   worth at most a few seconds of it. Fast tunnels carry the load, they are
//!   the ones that get the earliest blocks, and a slow or dead peer never
//!   holds more than a few.
//! * **By distance.** Each peer's round trip is measured too: the shortest
//!   time it has taken to answer. A peer that is asked little shows what its
//!   round trip lets through, not what it could send. So for the near zone
//!   of a starving stream a peer may hold what it delivers in twice the time
//!   it is away, where that is more than the usual second and a half, and
//!   shows more each time. And no answer is late before it could have
//!   arrived.
//! * **No copies up front.** A block is asked for again, on another tunnel,
//!   only when its request is late, and only within a budget. A late block
//!   comes before a first request: any peer of known speed that has room
//!   takes it. When a stream that is starving has nothing left to ask for,
//!   its tunnels overlap on what the player needs next; one that is short
//!   races a request only with a peer that should answer well before it.
//! * **On trial.** A peer that has shown nothing yet is tried on the blocks
//!   the player needs last, once others have shown what they can do.
//! * **Shared.** The first pieces (the near zone) are spread over several
//!   tunnels, so no piece the player needs next waits on one circuit.
//! * **Near zone first.** A stream that is starving asks for nothing past
//!   the near zone. One that is short goes on past it only with what a peer
//!   has to spare. The pieces kept for good (a file's head and tail) come
//!   right after the near zone and are fetched with what a peer has to
//!   spare, whatever the urgency.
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
/// For the near zone of a starving stream a peer may hold requests worth
/// this many times the time it is away, at its own speed, when that is
/// more than the second and a half above (and never more than `QUEUE_S`).
/// Asked for less than its circuit carries, a peer delivers what it is asked
/// per round trip and no more, and that is the speed it shows: with twice
/// that, it shows nearly twice as much a round trip later, until it shows
/// what it can really send.
///
/// How far away a peer is: its round trip less the time it takes to send
/// one block. For a slow peer most of the round trip is that sending, and
/// it is no further away for it.
const FAR_QUEUE: f64 = 2.0;
/// And it has room to spare while it holds no more than this many.
const FAR_SPARE: f64 = 1.5;
/// While a request's own answer is what is awaited, it may run over its
/// peer's round trip by this share of it before the peer counts as quiet.
const LAG_SLACK: f64 = 0.5;
/// While a stream is short, a request whose peer is still delivering is
/// raced only when a copy should be there well before it: in less than one
/// part in this many of the time the request still has, and sooner by the
/// urgency's floor.
const RACE_AHEAD: f64 = 2.0;
/// Blocks a peer of unknown speed may hold, to show what it can do.
const UNKNOWN_DEPTH: usize = 2;
/// A peer's speed is known once it has delivered something and has had
/// requests outstanding for this long.
const SAMPLE_TIME: Duration = Duration::from_millis(250);
/// How far back a peer's speed looks, in seconds with requests outstanding:
/// what arrived that long ago counts for about a third of what arrives now.
const SPEED_MEMORY_S: f64 = 2.0;
/// A peer of known speed is at work if it delivered within this.
const PROVEN_WITHIN: Duration = Duration::from_secs(1);
/// A lost block is left to the other tunnels for this long before it is
/// asked again on the tunnel it was lost on.
const SAME_TUNNEL_WAIT: Duration = Duration::from_secs(1);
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
/// After a peer that choked us serves us again, what it was asked before the
/// choke stays asked of it for this long. It should have dropped it, and
/// many peers do not: they go on answering.
const REPLAY_GRACE: Duration = Duration::from_secs(2);
/// The most requests a second that are given up as lost and asked again for
/// nothing. All of a device's circuits go through the same few guards and
/// can stall together; then everything outstanding looks lost at once.
const LOST_PER_S: f64 = 64.0;
/// How often late blocks are looked for when the last look found none, and
/// how often one peer looks again when there were some but none for it.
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
    /// The silence after which a peer delivering `rate` bytes a second has
    /// gone quiet: several times its usual gap between blocks.
    fn quiet_limit(self, rate: f64, timeout: Duration) -> Duration {
        Duration::from_secs_f64((self.late_multiple() * BLOCK / rate.max(1.0)).min(3600.0))
            .max(self.late_floor())
            .min(timeout)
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
    /// What is fetched, in the order it is fetched: the read-ahead in
    /// playback order, then anything else the caller wants (pieces kept for
    /// good, spare work).
    pub pieces: Vec<u32>,
    /// How many leading pieces are the near zone.
    pub near: usize,
    /// How many pieces right after the near zone are kept for good (the
    /// head and tail of a file, which a player reads when it opens it):
    /// fetched with what peers have to spare, whatever the urgency.
    pub pinned: usize,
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
    /// How many times the schedule was built anew.
    pub rebuilt: u64,
    /// Requests for a piece that was being fetched whole, cancelled because
    /// the piece came into the schedule. It stays at 0 when the window and
    /// the schedule are set together.
    pub taken_back_requests: u64,
    /// Requests sent for a piece that is not in the schedule: the engine
    /// fetches such a piece whole, and one peer may take it over from
    /// another. It stays at 0 when everything in the window is scheduled.
    pub unscheduled_requests: u64,
    /// Searches for a piece to take whole that a peer made, under the state
    /// lock held for writing, while a schedule was in force.
    pub whole_piece_searches: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BlockKey {
    pub piece: u32,
    pub block: u32,
}
/// Who sent a block of a piece that failed its check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockSender {
    pub block: u32,
    pub peer: PeerHandle,
    /// The tunnel the block came through, where that is known.
    pub tunnel: Option<TunnelId>,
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
    /// How long the answer should take: everything the peer had been asked
    /// for at that moment, at its speed, and no less than its round trip.
    /// `None` for a peer of unknown speed.
    wait: Option<Duration>,
    /// The peer has no earlier request for this block whose answer may
    /// still come: the time this one takes is the time the peer took.
    fresh: bool,
}
/// What a look for blocks to ask again found.
enum Scan {
    /// This block: its piece, its index, and whether its first request is
    /// lost, which costs no budget.
    Take(u32, usize, bool),
    /// Some, but none that the peer that asked may take.
    NotThisPeer,
    Nothing,
}
/// A request that was cancelled and whose answer may still arrive.
struct Retired {
    size: u32,
    /// Another copy of the block won, as opposed to the window moving on.
    lost_race: bool,
    /// The request was given up because its peer choked us and then served
    /// us again: the peer should have dropped it. If the answer comes after
    /// all and the block is still missing, it is kept.
    dropped: bool,
    at: Instant,
}
struct Block {
    size: u32,
    have: bool,
    winner: Option<PeerHandle>,
    /// The tunnel the winner's copy came through, where that is known.
    winner_tunnel: Option<TunnelId>,
    attempts: HashMap<PeerHandle, Attempt>,
    raced: bool,
}
struct Piece {
    blocks: Vec<Block>,
    started: Option<Instant>,
    used: HashSet<TunnelId>,
    assigned: HashMap<TunnelId, usize>,
    bad: HashSet<PeerHandle>,
    /// The failed copies of the piece point at `bad` in particular, or the
    /// piece is left to `only`: since when, or since the last block of it
    /// that arrived from a peer not passed over.
    pointed: Option<Instant>,
    /// The one peer that fetches the piece while `pointed` holds.
    only: Option<PeerHandle>,
    generation: u64,
    /// Every block before this one is held or has been asked for.
    first_free: usize,
}
/// A peer's measured speed, counted only while it has requests outstanding.
///
/// Every byte counts once, and for less the longer ago it arrived. Blocks
/// that arrive in a burst (a stalled circuit letting go, or this task held
/// up) are therefore spread over the wait before them, and do not read as a
/// moment of great speed.
#[derive(Default)]
struct Speed {
    /// Bytes received, each weighted down by the busy time since.
    weighted: f64,
    /// Busy time seen so far, in seconds.
    busy_s: f64,
    known: bool,
    /// The last moment the busy clock was read; `None` while nothing is
    /// outstanding.
    busy_since: Option<Instant>,
    last_arrival: Option<Instant>,
    /// When the peer choked us, while it does.
    choked_at: Option<Instant>,
    /// When it served us again after a choke, until what it was asked
    /// before that has been given up.
    unchoked_at: Option<Instant>,
    /// When this peer may look again for a block to ask again, and for one
    /// to race, after a look that found some but none it could take.
    next_scan: Option<Instant>,
    next_race: Option<Instant>,
    /// The shortest time it has taken to answer a request: its round trip,
    /// with the sending of one block.
    lag: Option<Duration>,
    /// When a request of its was last forgotten because its piece left the
    /// schedule. The answer may still come, and be taken for the answer to
    /// a later request for the same block.
    forgot_at: Option<Instant>,
    /// When the last request asked of it should be answered. The one asked
    /// after it comes after that: blocks asked for together arrive one
    /// after another, not all one round trip later.
    due: Option<Instant>,
}
impl Speed {
    fn note(&mut self, bytes: u32, still_busy: bool, now: Instant) {
        // Bytes count only against time the clock was running for: a block
        // that arrives with no clock started tells nothing about speed.
        if let Some(since) = self.busy_since {
            let dt = now.saturating_duration_since(since).as_secs_f64();
            self.weighted = self.weighted * (-dt / SPEED_MEMORY_S).exp() + f64::from(bytes);
            self.busy_s += dt;
            self.known |= self.weighted > 0.0 && self.busy_s >= SAMPLE_TIME.as_secs_f64();
        }
        self.last_arrival = Some(now);
        self.busy_since = still_busy.then_some(now);
    }
    /// Bytes per second of busy time, as it would read after `silent_s` more
    /// seconds with requests outstanding and nothing arriving.
    fn rate(&self, silent_s: f64) -> f64 {
        let span = SPEED_MEMORY_S * (1.0 - (-(self.busy_s + silent_s) / SPEED_MEMORY_S).exp());
        self.weighted * (-silent_s / SPEED_MEMORY_S).exp() / span.max(1e-3)
    }
    /// The measured speed, once it is known.
    fn measured(&self) -> Option<f64> {
        self.known.then(|| self.rate(0.0))
    }
    /// The speed to plan with: a peer that has gone silent with requests
    /// outstanding counts for less the longer it stays silent. Silence
    /// within its round trip is not held against it: what it was asked last
    /// cannot have been answered yet.
    fn current(&self, now: Instant) -> Option<f64> {
        let silent = self
            .busy_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
            .saturating_sub(self.lag.unwrap_or_default());
        self.known.then(|| self.rate(silent.as_secs_f64()))
    }
    /// Takes the time one answer took.
    fn answered_in(&mut self, took: Duration) {
        self.lag = Some(self.lag.map_or(took, |lag| lag.min(took)));
    }
}
/// What one request has come to.
struct Judged {
    /// It has been out for a while: long enough to be raced.
    old: bool,
    /// How long until its answer is expected; nothing once that moment has
    /// passed. `None` for a peer of unknown speed, of which nothing is
    /// expected.
    left: Option<Duration>,
    late: bool,
    /// As old as the timeout, and several times as old as it should have
    /// been: a peer that was given three seconds of work is not overdue
    /// with the last of it after five.
    overdue: bool,
    /// Since when it has been lost, if it is.
    lost_at: Option<Instant>,
}
/// What an asking peer has room for.
struct Room {
    /// It may take near-zone blocks.
    near: bool,
    /// It is known to be fast enough, and free enough, to take a copy of a
    /// request that is merely old.
    quick: bool,
    /// How long it should take to answer one more request; `None` for a peer
    /// of unknown speed.
    wait: Option<Duration>,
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
    /// How many lost requests may be given up for nothing right now, and
    /// when that was last topped up.
    lost_allowed: f64,
    lost_topped_up: Option<Instant>,
    /// Requests given up after an unchoke, for the engine to cancel at
    /// their peer.
    given_up: Vec<(PeerHandle, BlockKey)>,
    /// Peers banned for bad blocks: no piece is left to one of them.
    banned: HashSet<PeerHandle>,
}
impl Default for Urgent {
    fn default() -> Self {
        Self::new(
            UrgentConfig {
                pieces: Vec::new(),
                near: 0,
                pinned: 0,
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
                                winner_tunnel: None,
                                attempts: HashMap::new(),
                                raced: false,
                            })
                            .collect(),
                        started: None,
                        used: HashSet::new(),
                        assigned: HashMap::new(),
                        bad: HashSet::new(),
                        pointed: None,
                        only: None,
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
            banned: HashSet::new(),
            budget: BUDGET_START,
            first_open: 0,
            next_scan: None,
            next_race: None,
            lost_allowed: LOST_PER_S,
            lost_topped_up: None,
            given_up: Vec::new(),
        }
    }
    /// The requests given up since this was last asked: they are to be
    /// cancelled at their peers, where they still count as work owed.
    pub fn take_given_up(&mut self) -> Vec<(PeerHandle, BlockKey)> {
        std::mem::take(&mut self.given_up)
    }
    pub fn timeout(&self) -> Duration {
        self.cfg.block_timeout
    }
    pub fn urgency(&self) -> Urgency {
        self.cfg.urgency
    }
    /// Whether `cfg` asks for the same pieces, in the same order and zones:
    /// only how short the stream is may differ.
    pub fn same_plan(&self, cfg: &UrgentConfig) -> bool {
        self.cfg.pieces == cfg.pieces
            && self.cfg.near == cfg.near
            && self.cfg.pinned == cfg.pinned
            && self.cfg.spare == cfg.spare
            && self.cfg.min_tunnels == cfg.min_tunnels
            && self.cfg.block_timeout == cfg.block_timeout
    }
    /// Takes how short the stream is, and says whether that changed.
    pub fn set_urgency(&mut self, urgency: Urgency) -> bool {
        if self.cfg.urgency == urgency {
            return false;
        }
        self.cfg.urgency = urgency;
        // What counts as late has changed with it.
        self.next_scan = None;
        self.next_race = None;
        true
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
    /// Where the piece comes in the order things are fetched; `None` if it
    /// is not fetched.
    pub fn place(&self, p: u32) -> Option<usize> {
        self.cfg.pieces.iter().position(|id| *id == p)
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
    pub fn pinned(&self) -> usize {
        self.cfg.pinned
    }
    #[cfg(test)]
    pub fn spare(&self) -> usize {
        self.cfg.spare
    }
    /// The index in `cfg.pieces` at which spare work begins.
    fn spare_from(&self) -> usize {
        self.cfg.pieces.len().saturating_sub(self.cfg.spare)
    }
    pub(crate) fn record_taken_back(&mut self, requests: usize) {
        self.stats.taken_back_requests = self.stats.taken_back_requests.saturating_add(requests as u64);
    }
    pub(crate) fn record_whole_search(&mut self) {
        self.stats.whole_piece_searches = self.stats.whole_piece_searches.saturating_add(1);
    }
    pub(crate) fn record_unscheduled(&mut self) {
        self.stats.unscheduled_requests = self.stats.unscheduled_requests.saturating_add(1);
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
    pub fn peer_speed(&self, peer: PeerHandle) -> Option<f64> {
        self.speeds.get(&peer).and_then(Speed::measured)
    }
    /// The peer's round trip, once an answer has shown it.
    #[cfg(test)]
    pub fn peer_lag(&self, peer: PeerHandle) -> Option<Duration> {
        self.speeds.get(&peer).and_then(|s| s.lag)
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
                            dropped: false,
                            at: now,
                        };
                        self.retired.insert((peer, key), gone);
                        self.speeds.entry(peer).or_default().forgot_at = Some(now);
                        cancel.push((peer, key));
                    }
                }
            }
        }
        self.cfg = next.cfg;
        self.pieces = next.pieces;
        self.stats.rebuilt = self.stats.rebuilt.saturating_add(1);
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
        let pinned = self
            .cfg
            .pieces
            .iter()
            .skip(self.cfg.near)
            .take(self.cfg.pinned)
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
                pinned,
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
    /// raced. The near zone comes first; see `take_first` for what may be
    /// asked for past it.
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
        if let Some(speed) = self.speeds.get_mut(&peer)
            && let Some(at) = speed.unchoked_at
            && now.saturating_duration_since(at) >= REPLAY_GRACE
        {
            speed.unchoked_at = None;
            self.give_up_what_was_asked_before(peer, at, now);
        }
        let room = self.admit(peer, inflight, now)?;
        if let Some(since) = self.lost_topped_up.replace(now) {
            let earned = LOST_PER_S * now.saturating_duration_since(since).as_secs_f64();
            self.lost_allowed = (self.lost_allowed + earned).min(LOST_PER_S);
        }
        let proven = room.wait.is_some();
        let others_proven = !proven && self.proven_at_work(now);
        if self.may_scan(peer, false, now) {
            // A copy is asked of a peer that has shown its speed and has
            // room for a near block; of any peer when none that has is
            // still delivering.
            let trusted = room.near && !others_proven;
            match self.find_repeat(peer, tunnel, &has, available, trusted, None, now) {
                Scan::Take(id, block, lost) => {
                    return self.take_repeat(peer, tunnel, id, block, lost, room.wait, now);
                }
                Scan::NotThisPeer => self.speeds.entry(peer).or_default().next_scan = Some(now + SCAN_EVERY),
                Scan::Nothing => self.next_scan = Some(now + SCAN_EVERY),
            }
        }
        if let Some(key) = self.take_first(peer, tunnel, &has, available, &room, others_proven, now) {
            return Some(key);
        }
        if self.cfg.urgency != Urgency::Calm
            && room.quick
            && let Some(copy) = room.wait
            && self.may_scan(peer, true, now)
        {
            match self.find_repeat(peer, tunnel, &has, available, true, Some(copy), now) {
                Scan::Take(id, block, _) => {
                    return self.take_repeat(peer, tunnel, id, block, false, room.wait, now);
                }
                Scan::NotThisPeer => self.speeds.entry(peer).or_default().next_race = Some(now + SCAN_EVERY),
                Scan::Nothing => self.next_race = Some(now + SCAN_EVERY),
            }
        }
        None
    }

    /// Whether it is time for `peer` to look for a block to ask again
    /// (`racing`: for one to race). A look that finds nothing for anyone
    /// holds everyone back for a moment; one that finds nothing for the peer
    /// that asked holds back only that peer.
    fn may_scan(&self, peer: PeerHandle, racing: bool, now: Instant) -> bool {
        let own = self.speeds.get(&peer);
        let (all, own) = if racing {
            (self.next_race, own.and_then(|s| s.next_race))
        } else {
            (self.next_scan, own.and_then(|s| s.next_scan))
        };
        all.is_none_or(|at| now >= at) && own.is_none_or(|at| now >= at)
    }

    /// Whether some peer of known speed is delivering: it did within the
    /// last second, or within two of its round trips.
    fn proven_at_work(&self, now: Instant) -> bool {
        self.speeds.values().any(|s| {
            let within = PROVEN_WITHIN.max(s.lag.unwrap_or_default() * 2);
            s.known
                && s.last_arrival
                    .is_some_and(|last| now.saturating_duration_since(last) < within)
        })
    }

    /// Whether `peer` may be asked for one more block: what it already holds,
    /// plus this one, must be something it delivers soon. For the near zone
    /// of a starving stream, soon is a second and a half, or twice the
    /// peer's round trip where that is longer: see [`FAR_QUEUE`].
    fn admit(&mut self, peer: PeerHandle, inflight: usize, now: Instant) -> Option<Room> {
        let urgency = self.cfg.urgency;
        let starving = urgency == Urgency::Starving;
        let timeout = self.cfg.block_timeout;
        let speed = self.speeds.entry(peer).or_default();
        let lag = speed.lag.unwrap_or_default();
        let lag_s = lag.as_secs_f64();
        let secs = |s: f64| Duration::from_secs_f64(s.clamp(0.0, 3600.0));
        if inflight == 0 {
            // Idle time is not its fault: the clock restarts with the request.
            // Silence is. With the clock still running, nothing it was asked
            // for was answered at the end: it was all taken away. If it had
            // gone quiet by then (its round trip over, and nothing for as
            // long as makes a peer quiet), its old speed says nothing about
            // it now, and it is back on trial.
            if let Some(since) = speed.busy_since.take() {
                let silent = now.saturating_duration_since(since);
                if speed
                    .measured()
                    .is_some_and(|rate| silent >= lag + urgency.quiet_limit(rate, timeout))
                {
                    (speed.known, speed.weighted, speed.busy_s) = (false, 0.0, 0.0);
                }
            }
            speed.due = None;
            // No sooner than its round trip.
            return Some(Room {
                near: true,
                quick: speed.known,
                wait: speed
                    .measured()
                    .map(|rate| secs((BLOCK / rate.max(1.0)).max(lag_s))),
            });
        }
        let Some(bytes_per_s) = speed.current(now) else {
            return (inflight < UNKNOWN_DEPTH).then_some(Room {
                near: true,
                quick: false,
                wait: None,
            });
        };
        let gap_s = BLOCK / bytes_per_s.max(1.0);
        let queue_s = (inflight + 1) as f64 * gap_s;
        // How far away it is: see `FAR_QUEUE`.
        let away_s = (lag_s - gap_s).max(0.0);
        // When the answer should come: one block after the answer to the
        // request before it. Never sooner than the round trip or than its
        // place in the queue; never later than the round trip and
        // everything the peer holds.
        let after_last = speed
            .due
            .map_or(0.0, |due| due.saturating_duration_since(now).as_secs_f64())
            + gap_s;
        let soonest = queue_s.max(lag_s);
        let wait_s = after_last.clamp(soonest, soonest.max(lag_s + inflight as f64 * gap_s));
        (queue_s <= QUEUE_S).then_some(Room {
            near: !starving || queue_s <= QUICK_QUEUE_S.max(FAR_QUEUE * away_s),
            quick: queue_s <= QUICK_QUEUE_S.max(FAR_SPARE * away_s),
            wait: Some(secs(wait_s)),
        })
    }

    /// A peer that sent a bad block of this piece is passed over for a while,
    /// as long as others can do the work.
    ///
    /// After a failed check that is every sender of the failed copy, for
    /// the block timeout: nothing says which of them it was, and they are
    /// mostly not to blame. Once the failed copies point at some of them
    /// (`doubt`), or the piece is left to one peer (`leave_to`), it lasts
    /// for as long as the others keep delivering blocks of the piece: let
    /// back in after the timeout, the sender of the bad blocks would spoil
    /// the end of a copy that takes longer than that.
    fn avoids(
        p: &Piece,
        peer: PeerHandle,
        available: usize,
        now: Instant,
        timeout: Duration,
    ) -> bool {
        let within = |since: Option<Instant>| {
            since.is_some_and(|s| now.saturating_duration_since(s) < timeout)
        };
        if within(p.pointed)
            && let Some(only) = p.only
        {
            return peer != only;
        }
        p.bad.contains(&peer)
            && available > p.bad.len()
            && (within(p.pointed) || within(p.started))
    }

    /// What one request has come to: whether it is old (due), late,
    /// overdue (as old as the timeout and far behind), or lost, and since
    /// when it has been lost.
    ///
    /// Lost: its peer has been silent for the whole timeout, or choked us
    /// long enough ago that what it had not sent is gone (a choking peer
    /// drops its pending requests). Late: its peer has gone quiet for
    /// several times its usual gap between blocks, or the request has taken
    /// several times as long as it should have, although the peer still
    /// delivers.
    ///
    /// Silence counts from the moment an answer was due. Until a request is
    /// as old as its peer's round trip, less the peer's usual gap between
    /// blocks, its answer cannot be the next thing to arrive, and the
    /// peer's silence says nothing about it.
    fn judge(&self, other: PeerHandle, attempt: &Attempt, now: Instant) -> Judged {
        let urgency = self.cfg.urgency;
        let timeout = self.cfg.block_timeout;
        let speed = self.speeds.get(&other);
        let age = now.saturating_duration_since(attempt.since);
        let rate = speed.and_then(Speed::measured);
        let lag = speed.and_then(|s| s.lag).unwrap_or_default();
        let gap = rate.map_or(Duration::ZERO, |rate| {
            Duration::from_secs_f64((BLOCK / rate.max(1.0)).min(3600.0))
        });
        let due_from = attempt.since + lag.saturating_sub(gap);
        let last_arrival = speed.and_then(|s| s.last_arrival);
        let quiet_from = last_arrival.map_or(due_from, |last| last.max(due_from));
        // The peer has delivered nothing since this request's answer could
        // first have come: it is the round trip itself that may be running
        // long. Once something has arrived after that, the peer's usual gap
        // is all there is to wait for.
        let awaited = last_arrival.is_none_or(|last| due_from > last);
        let silent = now.saturating_duration_since(quiet_from);
        let mut lost_at = quiet_from + timeout;
        if let Some(choked) = speed.and_then(|s| s.choked_at) {
            lost_at = lost_at.min(choked + CHOKE_GRACE);
        }
        let mut quiet_limit = match rate {
            Some(rate) => urgency.quiet_limit(rate, timeout),
            None => urgency.late_unknown().min(timeout),
        };
        if awaited {
            quiet_limit = quiet_limit.max(lag.mul_f64(LAG_SLACK));
        }
        let floor = urgency.late_floor();
        let behind = attempt
            .wait
            .is_some_and(|wait| age >= wait.mul_f64(urgency.late_multiple()).max(floor));
        Judged {
            old: age >= floor,
            left: attempt.wait.map(|wait| wait.saturating_sub(age)),
            // As old as the timeout is late in itself only for a stream that
            // is behind. A calm one waits until the request is far behind
            // its turn: a peer may hold three seconds of work, and the last
            // of it is five seconds old whenever the peer slows a little.
            late: silent >= quiet_limit
                || behind
                || (age >= timeout && (urgency != Urgency::Calm || attempt.wait.is_none())),
            overdue: age >= timeout && (behind || attempt.wait.is_none()),
            lost_at: (now >= lost_at).then_some(lost_at),
        }
    }

    /// A block to ask for again.
    ///
    /// Without `racing`, only requests that are lost or late: a near block
    /// whose request is late, a far block whose request is overdue. With
    /// `racing` (how long the asking peer would take to answer), requests
    /// whose peer still delivers. While starving: those of the piece the
    /// player is waiting for once they are old, and every other near block
    /// whose answer is due. While short: those of the piece the player is
    /// waiting for that the asking peer would answer well before.
    ///
    /// A lost request is asked again of anyone, and costs nothing. Any other
    /// is asked again only of a `trusted` peer, on another tunnel, and paid
    /// for from the budget.
    #[allow(clippy::too_many_arguments)]
    fn find_repeat(
        &self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: &impl Fn(u32) -> bool,
        available: usize,
        trusted: bool,
        racing: Option<Duration>,
        now: Instant,
    ) -> Scan {
        let urgency = self.cfg.urgency;
        let spare_from = self.spare_from();
        let mut first_missing = true;
        let mut seen = false;
        for (idx, &id) in self.cfg.pieces.iter().enumerate() {
            let near = idx < self.cfg.near;
            // Past the near zone nothing is raced, and a stream that is
            // behind asks again only for what is kept for good.
            if !near
                && (racing.is_some()
                    || (urgency != Urgency::Calm && idx >= self.cfg.near + self.cfg.pinned))
            {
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
            if racing.is_some() && !(urgency == Urgency::Starving || waited_for) {
                continue;
            }
            // Whether this peer can serve the piece at all: asked only when
            // a block of it turns up.
            let mut usable = None;
            for (block, b) in p.blocks.iter().enumerate() {
                if b.have || b.attempts.is_empty() {
                    continue;
                }
                let (mut old, mut due, mut late, mut overdue, mut lost) =
                    (true, true, true, true, true);
                // The soonest an answer to any of its requests is expected.
                let mut soonest: Option<Duration> = None;
                let mut lost_since: Option<Instant> = None;
                // A request that is lost is not a copy on its way.
                let mut copies = 0;
                for (other, attempt) in &b.attempts {
                    let judged = self.judge(*other, attempt, now);
                    old &= judged.old;
                    due &= judged.left.is_none_or(|left| left.is_zero());
                    if let Some(left) = judged.left {
                        soonest = Some(soonest.map_or(left, |soonest| soonest.min(left)));
                    }
                    late &= judged.late;
                    overdue &= judged.overdue;
                    // Lost only when every request is, and since the last of them.
                    match judged.lost_at {
                        Some(at) => lost_since = Some(lost_since.map_or(at, |since| since.max(at))),
                        None => {
                            lost = false;
                            copies += 1;
                        }
                    }
                }
                let lost_since = lost_since.filter(|_| lost);
                // Given up for nothing, at a bounded rate; beyond it a lost
                // request is asked again like a late one, from the budget.
                let free = racing.is_none() && lost_since.is_some() && self.lost_allowed >= 1.0;
                let paid = self.budget >= 1.0
                    && match (racing, near) {
                        // A stream that is starving overlaps (every start
                        // and every seek is one): the piece the player
                        // waits for is raced as soon as its requests are
                        // old, anything else once its answer is due. It
                        // costs copies and buys seconds: with a stricter
                        // rule a start took one and a half to three
                        // seconds longer.
                        (Some(_), _) if urgency == Urgency::Starving => {
                            old && (waited_for || due) && copies < urgency.copies()
                        }
                        // A stream that is short has seconds in hand. Its
                        // requests are raced only when the copy should be
                        // there well before any answer that is expected;
                        // one that is due is not raced: its answer mostly
                        // comes a moment later, and when it does not, the
                        // request turns late.
                        (Some(copy), _) => {
                            old && copies < urgency.copies()
                                && soonest.is_none_or(|left| {
                                    copy.mul_f64(RACE_AHEAD) < left
                                        && copy + urgency.late_floor() <= left
                                })
                        }
                        (None, true) => late && copies < urgency.copies(),
                        // Spare work is asked again only when it is lost.
                        (None, false) => idx < spare_from && overdue && copies < 2,
                    };
                if !free && !paid {
                    continue;
                }
                seen = true;
                if b.attempts.contains_key(&peer) {
                    continue;
                }
                if !*usable.get_or_insert_with(|| {
                    has(id) && !Self::avoids(p, peer, available, now, self.cfg.block_timeout)
                }) {
                    break;
                }
                let same_tunnel = b.attempts.values().any(|a| a.tunnel == tunnel);
                // The tunnel a block was lost on is asked again only when
                // there is no other, or when the others have left it lying.
                let left_lying = lost_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= SAME_TUNNEL_WAIT);
                if free && (!same_tunnel || available < 2 || left_lying) {
                    return Scan::Take(id, block, true);
                }
                if paid && !same_tunnel && trusted {
                    return Scan::Take(id, block, false);
                }
            }
        }
        if seen {
            Scan::NotThisPeer
        } else {
            Scan::Nothing
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn take_repeat(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        id: u32,
        block: usize,
        lost: bool,
        wait: Option<Duration>,
        now: Instant,
    ) -> Option<BlockKey> {
        let timeout = self.cfg.block_timeout;
        let p = self.pieces.get_mut(&id)?;
        let b = p.blocks.get_mut(block)?;
        if lost {
            self.lost_allowed -= 1.0;
            self.stats.timed_out_blocks = self.stats.timed_out_blocks.saturating_add(1);
        } else {
            self.budget -= 1.0;
            if !b.raced {
                self.stats.raced_blocks = self.stats.raced_blocks.saturating_add(1);
                b.raced = true;
            }
        }
        let key = BlockKey {
            piece: id,
            block: u32::try_from(block).expect("piece block index fits the protocol"),
        };
        let fresh = Self::asked(&mut self.retired, &mut self.speeds, peer, key, wait, timeout, now);
        let since = now;
        b.attempts.insert(peer, Attempt { tunnel, since, wait, fresh });
        p.used.insert(tunnel);
        Some(key)
    }

    /// The first block nobody has been asked for, in playback order. A peer
    /// `on_trial` (it has shown nothing yet, and others have) is given the
    /// last one instead: what the player needs last of what is being worked
    /// on, so that a peer that never delivers holds up nothing.
    #[allow(clippy::too_many_arguments)]
    fn take_first(
        &mut self,
        peer: PeerHandle,
        tunnel: TunnelId,
        has: &impl Fn(u32) -> bool,
        available: usize,
        room: &Room,
        on_trial: bool,
        now: Instant,
    ) -> Option<BlockKey> {
        let timeout = self.cfg.block_timeout;
        let spare_from = self.spare_from();
        let spread = (self.cfg.min_tunnels as usize).min(available.max(1));
        let mut pick = None;
        let mut idx = self.first_open;
        while idx < self.cfg.pieces.len() {
            let id = self.cfg.pieces[idx];
            let near = idx < self.cfg.near;
            // The near zone comes first: this loop is in playback order.
            // Past it, a stream that is starving asks for nothing, so that
            // every peer stays free for what the player needs next. A stream
            // that is short goes on only with a peer that has room to spare:
            // working on the near zone alone it could never hold more than
            // the near zone, and would stay short for good although it had
            // the capacity to build its read-ahead.
            //
            // What is kept for good comes right after the near zone, and is
            // fetched with what a peer has to spare whatever the urgency: a
            // player reads the end of the file when it opens it, and a
            // stream that is starting is starving.
            if !near {
                let pinned = idx < self.cfg.near + self.cfg.pinned;
                let allowed = match self.cfg.urgency {
                    Urgency::Calm => true,
                    Urgency::Short => room.quick,
                    Urgency::Starving => pinned && room.quick,
                };
                if !allowed {
                    break;
                }
            }
            // Spare work goes only to a peer that keeps room for the player,
            // and only while the stream is calm.
            let spare = idx >= spare_from;
            if spare && !(room.quick && self.cfg.urgency == Urgency::Calm) {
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
            if Self::avoids(p, peer, available, now, timeout) {
                continue;
            }
            let age = p.started.map(|s| now.saturating_duration_since(s));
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
            pick = Some((id, spare));
            if !on_trial {
                break;
            }
        }
        let (id, spare) = pick?;
        let p = self.pieces.get_mut(&id)?;
        let block = if on_trial {
            p.blocks
                .iter()
                .rposition(|b| !b.have && b.attempts.is_empty())?
        } else {
            p.first_free += 1;
            p.first_free - 1
        };
        p.started.get_or_insert(now);
        p.used.insert(tunnel);
        *p.assigned.entry(tunnel).or_default() += 1;
        let key = BlockKey {
            piece: id,
            block: u32::try_from(block).expect("piece block index fits the protocol"),
        };
        let (since, wait) = (now, room.wait);
        let fresh = Self::asked(&mut self.retired, &mut self.speeds, peer, key, wait, timeout, now);
        p.blocks[block]
            .attempts
            .insert(peer, Attempt { tunnel, since, wait, fresh });
        // Repeats are a share of what the player is asked for; spare
        // work does not pay for them.
        if !spare {
            let urgency = self.cfg.urgency;
            self.budget =
                (self.budget + urgency.budget_share()).min(urgency.budget_cap().max(self.budget));
        }
        Some(key)
    }

    /// `peer` is being asked for `key`, to be answered after `wait`: its
    /// clock starts. Returns whether the answer will be the answer to this
    /// request for certain: the peer has no cancelled request for the same
    /// block that may still be answered, and none of its requests was
    /// forgotten a moment ago.
    #[allow(clippy::too_many_arguments)]
    fn asked(
        retired: &mut HashMap<(PeerHandle, BlockKey), Retired>,
        speeds: &mut HashMap<PeerHandle, Speed>,
        peer: PeerHandle,
        key: BlockKey,
        wait: Option<Duration>,
        timeout: Duration,
        now: Instant,
    ) -> bool {
        let again = retired.remove(&(peer, key)).is_some();
        let speed = speeds.entry(peer).or_default();
        speed.busy_since.get_or_insert(now);
        if let Some(wait) = wait {
            speed.due = Some(now + wait);
        }
        !again
            && speed
                .forgot_at
                .is_none_or(|at| now.saturating_duration_since(at) >= timeout)
    }

    pub fn arrive(&mut self, peer: PeerHandle, key: BlockKey, size: u32, now: Instant) -> Arrival {
        if let Some(expected) = self.retired.remove(&(peer, key)) {
            if size == expected.size {
                // A request given up at an unchoke, answered after all.
                let block = self
                    .pieces
                    .get_mut(&key.piece)
                    .and_then(|p| p.blocks.get_mut(key.block as usize));
                let mut another_won = expected.lost_race;
                if expected.dropped
                    && let Some(b) = block
                {
                    if !b.have {
                        // Its request was retired, and its tunnel with it.
                        return Arrival::Keep(self.won(peer, key, None, now));
                    }
                    another_won = true;
                }
                let cause = if another_won {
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
        if b.size != size {
            return Arrival::Unexpected;
        }
        let Some(attempt) = b.attempts.remove(&peer) else {
            return Arrival::Unexpected;
        };
        if attempt.fresh {
            let took = now.saturating_duration_since(attempt.since);
            self.speeds.entry(peer).or_default().answered_in(took);
        }
        Arrival::Keep(self.won(peer, key, Some(attempt.tunnel), now))
    }
    /// `peer`'s copy of the block is the one that is kept. Returns the
    /// peers whose requests for it are now to be cancelled.
    fn won(
        &mut self,
        peer: PeerHandle,
        key: BlockKey,
        tunnel: Option<TunnelId>,
        now: Instant,
    ) -> Vec<PeerHandle> {
        let Some(p) = self.pieces.get_mut(&key.piece) else {
            return Vec::new();
        };
        // The peers not passed over are delivering: the others keep waiting.
        // A block from one that was let in after the wait says nothing of
        // the kind, or the helper would shut itself out again.
        let favoured = match p.only {
            Some(only) => peer == only,
            None => !p.bad.contains(&peer),
        };
        if p.pointed.is_some() && favoured {
            p.pointed = Some(now);
        }
        let Some(b) = p.blocks.get_mut(key.block as usize) else {
            return Vec::new();
        };
        b.attempts.remove(&peer);
        b.have = true;
        b.winner = Some(peer);
        b.winner_tunnel = tunnel;
        let size = b.size;
        let mut cancel: Vec<_> = b.attempts.drain().map(|(peer, _)| peer).collect();
        cancel.sort();
        for &peer in &cancel {
            let loser = Retired {
                size,
                lost_race: true,
                dropped: false,
                at: now,
            };
            self.retired.insert((peer, key), loser);
        }
        cancel
    }
    /// Takes back everything `peer` was asked for and has not delivered.
    fn give_back(&mut self, peer: PeerHandle) {
        for p in self.pieces.values_mut() {
            // What was left to it is anybody's: nobody waits for a peer
            // that is gone.
            if p.only == Some(peer) {
                p.only = None;
            }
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
    /// The peer serves us again. What it was asked before the choke stays
    /// asked of it for a moment, and goes on counting as work it owes: it
    /// should have dropped it, and many peers go on answering instead.
    /// Asked again at once for the same blocks (the first free ones), such a
    /// peer sent each of them twice.
    pub fn unchoked(&mut self, peer: PeerHandle, now: Instant) {
        if let Some(speed) = self.speeds.get_mut(&peer) {
            speed.choked_at = None;
            speed.busy_since = None;
            speed.unchoked_at = Some(now);
        }
    }
    /// Two seconds after it served us again: what the peer was asked before
    /// that and has not answered is free to be asked for again, of it or of
    /// anyone. An answer that comes after all is still kept if its block is
    /// missing.
    fn give_up_what_was_asked_before(&mut self, peer: PeerHandle, unchoked_at: Instant, now: Instant) {
        for (&id, p) in &mut self.pieces {
            for (block, b) in p.blocks.iter_mut().enumerate() {
                if b.attempts.get(&peer).is_some_and(|a| a.since <= unchoked_at) {
                    b.attempts.remove(&peer);
                    p.first_free = 0;
                    let key = BlockKey {
                        piece: id,
                        block: u32::try_from(block).expect("piece block index fits the protocol"),
                    };
                    let given_up = Retired {
                        size: b.size,
                        lost_race: false,
                        dropped: true,
                        at: now,
                    };
                    self.retired.insert((peer, key), given_up);
                    self.given_up.push((peer, key));
                }
            }
        }
        self.first_open = 0;
    }
    /// The failed copies of the piece point at these of its senders, and
    /// not at all of them: only they are passed over while it is fetched
    /// again.
    pub fn doubt(&mut self, id: u32, peers: &[PeerHandle], now: Instant) {
        if let Some(p) = self.pieces.get_mut(&id) {
            p.bad = peers.iter().copied().collect();
            p.pointed = Some(now);
            p.only = None;
        }
    }
    /// The failed copies of the piece do not say whose blocks are bad: the
    /// next copy is one peer's alone, so that it shows by itself. The others
    /// wait for as long as it delivers.
    ///
    /// It is the first of `candidates` that is still there: connected (a
    /// peer that goes is forgotten here) and not banned. With none of them
    /// left the piece is left to nobody. Returns the peer chosen.
    pub fn leave_to(
        &mut self,
        id: u32,
        candidates: &[PeerHandle],
        now: Instant,
    ) -> Option<PeerHandle> {
        let peer = *candidates
            .iter()
            .find(|c| self.speeds.contains_key(c) && !self.banned.contains(c))?;
        let p = self.pieces.get_mut(&id)?;
        p.pointed = Some(now);
        p.only = Some(peer);
        Some(peer)
    }
    /// `peer` is banned and will not be back: what was left to it is
    /// anybody's at once.
    pub fn banned(&mut self, peer: PeerHandle) {
        self.banned.insert(peer);
        for p in self.pieces.values_mut() {
            if p.only == Some(peer) {
                p.only = None;
            }
        }
    }
    /// The piece failed its check: every block of it is wanted again.
    /// Returns who sent each block of the failed copy, in block order.
    pub fn hash_failed(&mut self, id: u32) -> Vec<BlockSender> {
        let mut senders = Vec::new();
        if let Some(p) = self.pieces.get_mut(&id) {
            p.generation = p.generation.wrapping_add(1);
            p.used.clear();
            p.assigned.clear();
            // What the copies before said is decided afresh for this one.
            p.pointed = None;
            p.only = None;
            let now = Instant::now();
            p.started = Some(now);
            p.first_free = 0;
            for (block, b) in p.blocks.iter_mut().enumerate() {
                let tunnel = b.winner_tunnel.take();
                if let Some(peer) = b.winner.take() {
                    p.bad.insert(peer);
                    senders.push(BlockSender {
                        block: u32::try_from(block).expect("piece block index fits the protocol"),
                        peer,
                        tunnel,
                    });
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
                            dropped: false,
                            at: now,
                        },
                    );
                }
                b.have = false;
                b.raced = false;
            }
            self.first_open = 0;
        }
        senders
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
            pinned: 0,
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
    /// the last of them answering all that was still asked of it.
    fn teach(u: &mut Urgent, p: u16, bytes_per_s: u32, now: Instant) {
        let start = now - Duration::from_secs(1);
        u.note_arrival(peer(p), 0, 1, start);
        for i in 1..=128u64 {
            let at = start + Duration::from_micros(7812 * i + i / 2);
            u.note_arrival(peer(p), bytes_per_s / 128, usize::from(i < 128), at);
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
        let speed = u.peer_speed(peer(1)).unwrap();
        assert!((speed / f64::from(MIB) - 1.0).abs() < 0.005, "{speed}");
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
    fn a_peer_that_went_silent_is_asked_for_no_more_while_it_owes_something() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 16384, t);
        assert!(ask(&mut u, 1, 0, 0, t).is_some());
        let later = t + Duration::from_secs(60);
        assert!(ask(&mut u, 1, 0, 1, later).is_none());
        // With nothing asked of it any more, it may show what it can do.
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
    fn a_stream_that_is_short_goes_on_past_the_near_zone_only_with_room_to_spare() {
        let t = Instant::now();
        for (urgency, far) in [(Calm, true), (Short, true), (Starving, false)] {
            let mut u = book(&[7, 8], 1, urgency, 1, 4);
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            // Everything the player needs next is asked for. A calm stream
            // goes on to what lies further ahead. So does a short one, from
            // a peer that has room to spare: working on the near zone alone
            // it could never hold more than the near zone, and would stay
            // short for good. A starving one keeps every peer free.
            assert_eq!(
                ask(&mut u, 1, 0, 4, t).map(|b| b.piece),
                far.then_some(8),
                "{urgency:?}"
            );
        }
        // Not from a peer whose queue is long: what it is asked for next
        // must not wait behind work the player does not need yet.
        let mut u = book(&[7, 8], 1, Short, 1, 4);
        teach(&mut u, 1, MIB, t);
        teach(&mut u, 2, 64 * MIB, t);
        for inflight in 0..4 {
            assert_eq!(ask(&mut u, 2, 1, inflight, t).unwrap().piece, 7);
        }
        // 110 requests are 1.7 s of peer 1's megabyte a second.
        assert_eq!(ask(&mut u, 1, 0, 110, t), None);
        assert_eq!(ask(&mut u, 1, 0, 50, t).map(|b| b.piece), Some(8));
    }
    /// Peer 1 (tunnel 0) takes both near pieces at `t`, delivers the first
    /// two blocks of piece 7, and is still delivering just before `at`. It
    /// sends eight blocks a second: its last block is expected a second
    /// after `t`.
    fn two_near_pieces_half_delivered(urgency: Urgency, t: Instant, at: Instant) -> Urgent {
        let mut u = book(&[7, 8], 2, urgency, 1, 4);
        teach(&mut u, 1, 128 * 1024, t);
        for inflight in 0..8 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
        }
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
        // Old enough to be raced by a stream that is short, and not yet four
        // times as long as it should have taken.
        let at = t + ms(1400);
        let mut u = two_near_pieces_half_delivered(Calm, t, at);
        assert!(ask(&mut u, 2, 1, 0, at).is_none());
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn while_short_only_the_piece_the_player_waits_for_is_raced() {
        // Peer 1 delivers two blocks a second and holds three seconds of
        // work: the four blocks of the first piece, expected after 0.5, 1,
        // 1.5 and 2 s, and two of the second.
        let book_at = |at: Instant, t: Instant| {
            let mut u = book(&[7, 8], 2, Short, 1, 4);
            teach(&mut u, 1, 32 * 1024, t);
            for inflight in 0..6 {
                assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
            }
            teach(&mut u, 2, 64 * MIB, t);
            u.note_arrival(peer(1), 0, 6, at - ms(10));
            // Peer 2 takes what nobody has been asked for.
            assert_eq!(ask(&mut u, 2, 1, 0, at), Some(BlockKey { piece: 8, block: 2 }));
            assert_eq!(ask(&mut u, 2, 1, 1, at), Some(BlockKey { piece: 8, block: 3 }));
            u
        };
        let t = Instant::now();
        // Not before the requests are half a second old.
        let mut early = book_at(t + ms(400), t);
        assert!(ask(&mut early, 2, 1, 2, t + ms(400)).is_none());
        // At 600 ms the first block is due any moment and the second in
        // 400 ms: a copy would gain less than half a second. The third and
        // fourth have 900 and 1400 ms to go.
        let at = t + ms(600);
        let mut u = book_at(at, t);
        assert_eq!(ask(&mut u, 2, 1, 2, at), Some(BlockKey { piece: 7, block: 2 }));
        assert_eq!(ask(&mut u, 2, 1, 3, at), Some(BlockKey { piece: 7, block: 3 }));
        // The second piece is not the one the player waits for.
        assert!(ask(&mut u, 2, 1, 4, at).is_none());
        assert_eq!(u.stats().raced_blocks, 2);
    }
    #[test]
    fn while_starving_every_old_near_request_is_raced_in_playback_order() {
        let t = Instant::now();
        // Peer 1 delivers eight blocks a second and was asked for eight:
        // after 1.1 s every one of them is due.
        let at = t + ms(1100);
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
        // Two blocks a second: what peer 1 is asked for takes a while.
        teach(&mut u, 1, 32 * 1024, t);
        teach(&mut u, 2, 64 * MIB, t);
        ask(&mut u, 1, 0, 0, t).unwrap();
        ask(&mut u, 1, 0, 1, t).unwrap();
        let at = t + ms(600);
        // Peer 1 is still delivering, and neither request is far behind its
        // turn: the first, expected after half a second, is old, not late.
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
    fn a_peer_that_unchokes_is_given_two_seconds_to_answer_what_it_was_asked_before() {
        let mut u = book(&[7, 8], 2, Calm, 1, 4);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..4 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        u.choked(peer(1), t);
        u.unchoked(peer(1), t + ms(100));
        // It should have dropped what it was asked, and many peers do not:
        // they go on answering. Asked again at once for the same blocks (the
        // first free ones), such a peer sent each of them twice. For two
        // seconds they stay asked of it, and it is given what comes next.
        assert_eq!(ask(&mut u, 1, 0, 0, t + ms(150)).unwrap().piece, 8);
        // Until then they also count as work it owes: nothing was given up.
        assert!(u.take_given_up().is_empty());
        // What it has not answered by then is free to be asked for again,
        // of it or of anyone, and costs nothing. The engine is told which
        // requests those were, to cancel them at the peer.
        assert_eq!(
            ask(&mut u, 1, 0, 1, t + ms(2200)),
            Some(BlockKey { piece: 7, block: 0 })
        );
        let given_up = u.take_given_up();
        assert_eq!(given_up.len(), 4);
        assert!(given_up.iter().all(|(p, key)| *p == peer(1) && key.piece == 7));
        assert!(u.take_given_up().is_empty());
        assert_eq!((u.stats().timed_out_blocks, u.stats().raced_blocks), (0, 0));
    }
    #[test]
    fn an_answer_that_comes_after_the_unchoke_is_kept_if_the_block_is_still_missing() {
        // Not every peer drops what it was asked when it chokes. One that
        // unchokes and then sends it after all is sending blocks that are
        // still wanted: thrown away, each had to be fetched again.
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        u.choked(peer(1), t);
        u.unchoked(peer(1), t + ms(100));
        let (first, second) = (BlockKey { piece: 7, block: 0 }, BlockKey { piece: 7, block: 1 });
        assert!(u.knows(peer(1), first));
        assert!(matches!(u.arrive(peer(1), first, 16384, t + ms(150)), Arrival::Keep(_)));
        // Two seconds on the rest is given up and peer 2 is asked for it.
        teach(&mut u, 2, 64 * MIB, t);
        assert_eq!(ask(&mut u, 1, 0, 0, t + ms(2200)), Some(second));
        let third = BlockKey { piece: 7, block: 2 };
        assert_eq!(ask(&mut u, 2, 1, 0, t + ms(2200)), Some(third));
        // Peer 1 sends its old answer for that block after all, before peer
        // 2 does: it is still listened to, and kept.
        assert!(u.knows(peer(1), third));
        assert!(matches!(u.arrive(peer(1), third, 16384, t + ms(2300)), Arrival::Keep(_)));
        // Peer 2's copy then lost the race, and is counted as that.
        assert_eq!(u.arrive(peer(2), third, 16384, t + ms(2400)), Arrival::Duplicate);
        let s = u.stats();
        assert_eq!((s.lost_race_bytes, s.cancelled_bytes), (16384, 0));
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
    fn only_the_doubted_senders_of_a_failed_piece_are_passed_over() {
        // Four peers on four tunnels (`ask` says four have live peers), and
        // each delivers one block of the piece.
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        for p in 1..=4u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        for p in 1..=4u16 {
            let b = ask(&mut u, p, u32::from(p), 0, t).unwrap();
            assert!(matches!(u.arrive(peer(p), b, 16384, t), Arrival::Keep(_)));
        }
        // All four had a hand in the failed copy: passing all of them over
        // would leave nobody. The copies point at peer 3.
        u.hash_failed(7);
        u.doubt(7, &[peer(3)], t);
        assert!(ask(&mut u, 3, 3, 0, t).is_none(), "the doubted sender waits");
        assert!(ask(&mut u, 1, 1, 0, t).is_some(), "the others fetch it again");
        // Not for ever: once the block timeout (five seconds here) has
        // passed, anyone may help.
        assert!(ask(&mut u, 3, 3, 0, t + Duration::from_secs(6)).is_some());
    }
    #[test]
    fn the_doubted_stay_passed_over_while_the_others_deliver() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=4u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        for p in 1..=4u16 {
            let b = ask(&mut u, p, u32::from(p), 0, t).unwrap();
            assert!(matches!(u.arrive(peer(p), b, 16384, t), Arrival::Keep(_)));
        }
        u.hash_failed(7);
        u.doubt(7, &[peer(3)], t);
        // Peer 1 fetches the piece again, and a block of it arrives after
        // four seconds: a big piece on slow tunnels.
        let b = ask(&mut u, 1, 1, 0, t).unwrap();
        let late = t + Duration::from_secs(4);
        assert!(matches!(u.arrive(peer(1), b, 16384, late), Arrival::Keep(_)));
        // Six seconds after the failure, past the block timeout of five,
        // the others are still at it: the doubted sender keeps waiting, or
        // it would spoil the end of the copy.
        assert!(ask(&mut u, 3, 3, 0, t + Duration::from_secs(6)).is_none());
        // Nothing more arrives: five seconds after the last block anyone
        // may help.
        assert!(ask(&mut u, 3, 3, 0, t + Duration::from_secs(10)).is_some());
    }
    #[test]
    fn a_piece_left_to_one_peer_is_fetched_by_that_peer_alone() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=2u16 {
            teach(&mut u, p, 64 * MIB, t);
            let b = ask(&mut u, p, u32::from(p), 0, t).unwrap();
            assert!(matches!(u.arrive(peer(p), b, 16384, t), Arrival::Keep(_)));
        }
        // Both had a hand in the failed copies and nothing tells them
        // apart: the next copy is peer 2's alone.
        u.hash_failed(7);
        u.leave_to(7, &[peer(2)], t);
        assert!(ask(&mut u, 1, 1, 0, t).is_none(), "the other waits");
        let b = ask(&mut u, 2, 2, 0, t).unwrap();
        let late = t + Duration::from_secs(4);
        assert!(matches!(u.arrive(peer(2), b, 16384, late), Arrival::Keep(_)));
        assert!(
            ask(&mut u, 1, 1, 0, t + Duration::from_secs(6)).is_none(),
            "for as long as it delivers"
        );
        // It has stopped delivering: the piece is anybody's again.
        assert!(ask(&mut u, 1, 1, 0, t + Duration::from_secs(10)).is_some());
    }
    #[test]
    fn a_piece_left_to_a_peer_that_is_banned_is_anybodys_at_once() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=2u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        u.hash_failed(7);
        u.leave_to(7, &[peer(2)], t);
        // The peer's own copy of another piece failed through a second
        // tunnel, and it is banned: nobody else has to wait five seconds
        // for a peer that will not be back. One tunnel has a live peer.
        u.banned(peer(2));
        assert!(
            u.next_block(peer(1), TunnelId(1), |_| true, 1, 0, t)
                .is_some()
        );
    }
    #[test]
    fn a_piece_is_left_to_the_first_candidate_that_is_still_there() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=3u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        // Peer 2 sent most of the last copy, but its connection has gone
        // since; peer 3 was banned a moment ago and is on its way out.
        u.forget_peer(peer(2));
        u.banned(peer(3));
        u.hash_failed(7);
        assert_eq!(
            u.leave_to(7, &[peer(2), peer(3), peer(1)], t),
            Some(peer(1))
        );
        assert!(ask(&mut u, 1, 1, 0, t).is_some());
        // With nobody left to choose, the piece is left to nobody.
        u.hash_failed(7);
        assert_eq!(u.leave_to(7, &[peer(2), peer(3)], t), None);
        assert!(ask(&mut u, 1, 1, 0, t).is_some(), "and anyone may fetch it");
    }
    #[test]
    fn a_piece_left_to_a_peer_that_leaves_is_anybodys_at_once() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=2u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        u.hash_failed(7);
        u.leave_to(7, &[peer(2)], t);
        assert!(ask(&mut u, 1, 1, 0, t).is_none());
        // Its tunnel was replaced, or its connection died: not banned, but
        // gone for now. Nobody waits five seconds for it.
        u.forget_peer(peer(2));
        assert!(ask(&mut u, 1, 1, 0, t + ms(100)).is_some());
    }
    #[test]
    fn a_helper_let_in_after_the_wait_is_not_shut_out_by_its_own_block() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        for p in 1..=2u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        // Left to peer 2, which is there but delivers nothing.
        u.hash_failed(7);
        u.leave_to(7, &[peer(2)], t);
        assert!(ask(&mut u, 1, 1, 0, t + ms(1000)).is_none());
        // After the block timeout peer 1 may help, and its block arrives.
        let later = t + ms(6000);
        let b = ask(&mut u, 1, 1, 0, later).expect("anyone may help now");
        assert!(matches!(u.arrive(peer(1), b, 16384, later + ms(10)), Arrival::Keep(_)));
        // That block is not peer 2 delivering: the wait does not start again.
        assert!(ask(&mut u, 1, 1, 0, later + ms(20)).is_some());
    }
    #[test]
    fn a_doubted_sender_let_in_after_the_wait_is_not_shut_out_by_its_own_block() {
        let mut u = book(&[7], 1, Calm, 1, 64);
        let t = Instant::now();
        for p in 1..=4u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        u.hash_failed(7);
        u.doubt(7, &[peer(3)], t);
        assert!(ask(&mut u, 3, 3, 0, t + ms(1000)).is_none());
        // The others deliver nothing: after the timeout it may help.
        let later = t + ms(6000);
        let b = ask(&mut u, 3, 3, 0, later).expect("nobody else delivers");
        assert!(matches!(u.arrive(peer(3), b, 16384, later + ms(10)), Arrival::Keep(_)));
        assert!(ask(&mut u, 3, 3, 0, later + ms(20)).is_some());
    }
    #[test]
    fn a_piece_that_fails_again_is_no_longer_left_to_one_peer() {
        let mut u = book(&[7], 1, Calm, 1, 8);
        let t = Instant::now();
        for p in 1..=2u16 {
            teach(&mut u, p, 64 * MIB, t);
        }
        u.hash_failed(7);
        u.leave_to(7, &[peer(2)], t);
        // Two tunnels have live peers (`ask` would say four).
        let ask_of_two = |u: &mut Urgent, p: u16| {
            u.next_block(peer(p), TunnelId(u32::from(p)), |_| true, 2, 0, t)
        };
        assert!(ask_of_two(&mut u, 1).is_none());
        // Its copy failed as well: what is decided next starts afresh.
        u.hash_failed(7);
        assert!(ask_of_two(&mut u, 1).is_some());
    }
    #[test]
    fn hash_failed_reports_each_blocks_sender_and_tunnel() {
        let mut u = book(&[7], 1, Calm, 1, 2);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        teach(&mut u, 2, 64 * MIB, t);
        // Peer 1 on tunnel 1 and peer 2 on tunnel 2 each deliver one block.
        let first = ask(&mut u, 1, 1, 0, t).unwrap();
        let second = ask(&mut u, 2, 2, 0, t).unwrap();
        assert_ne!(first.block, second.block);
        assert!(matches!(u.arrive(peer(1), first, 16384, t), Arrival::Keep(_)));
        assert!(matches!(u.arrive(peer(2), second, 16384, t), Arrival::Keep(_)));
        let senders: Vec<_> = u
            .hash_failed(7)
            .into_iter()
            .map(|s| (s.block, s.peer, s.tunnel))
            .collect();
        let mut want = vec![
            (first.block, peer(1), Some(TunnelId(1))),
            (second.block, peer(2), Some(TunnelId(2))),
        ];
        want.sort();
        assert_eq!(senders, want);
        // The copy is gone: nobody is reported for it twice.
        assert!(u.hash_failed(7).is_empty());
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
    /// Steady arrivals for `p` from `from` to `to` at `bytes_per_s`, with
    /// `inflight` requests still outstanding after each.
    fn steady(u: &mut Urgent, p: u16, bytes_per_s: u64, from: Instant, to: Instant, inflight: usize) {
        let gap = Duration::from_micros(16384 * 1_000_000 / bytes_per_s);
        let mut at = from + gap;
        while at <= to {
            u.note_arrival(peer(p), 16384, inflight, at);
            at += gap;
        }
    }
    #[test]
    fn a_peer_that_is_being_fed_takes_a_late_near_block_before_a_first_one() {
        for urgency in [Calm, Short] {
            let mut u = book(&[7, 8, 9], 3, urgency, 1, 4);
            let t = Instant::now();
            // Peer 1 took the piece the player needs next, and went silent.
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            // Peer 2, on another tunnel, delivers 1 MiB/s and holds 127
            // requests, two seconds of its speed, as a peer that is being
            // fed does.
            teach(&mut u, 2, MIB, t);
            let at = t + ms(1100);
            steady(&mut u, 2, MIB.into(), t, at, 127);
            assert_eq!(
                ask(&mut u, 2, 1, 127, at),
                Some(BlockKey { piece: 7, block: 0 }),
                "{urgency:?}"
            );
            assert_eq!(u.stats().raced_blocks, 1);
        }
    }
    #[test]
    fn an_asker_that_cannot_take_a_late_block_does_not_hold_back_one_that_can() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        teach(&mut u, 2, 64 * MIB, t);
        teach(&mut u, 3, 64 * MIB, t);
        let at = t + ms(1100);
        // Peer 3 is on the silent peer's own tunnel: no copy for it.
        assert!(ask(&mut u, 3, 0, 0, at).is_none());
        // Peer 2, on another tunnel, asks in the same instant.
        assert_eq!(ask(&mut u, 2, 1, 0, at), Some(BlockKey { piece: 7, block: 0 }));
    }
    #[test]
    fn the_ask_that_follows_a_repeat_does_not_delay_the_next_repeat() {
        // Starving. Peer 1 took the piece the player waits for, and went
        // silent.
        let mut u = book(&[7, 8], 2, Starving, 1, 4);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..4 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        // Peers 2 and 3 deliver 1 MiB/s and hold 94 requests each: one more
        // is just within the second and a half a starving stream allows.
        teach(&mut u, 2, MIB, t);
        teach(&mut u, 3, MIB, t);
        let at = t + ms(400);
        steady(&mut u, 2, MIB.into(), t, at, 94);
        steady(&mut u, 3, MIB.into(), t, at, 94);
        assert_eq!(ask(&mut u, 2, 1, 94, at), Some(BlockKey { piece: 7, block: 0 }));
        // Its loop asks once more, and now it has no room.
        assert!(ask(&mut u, 2, 1, 95, at).is_none());
        // Peer 3 has room: the next late block is its to take, not a first
        // request for the piece after.
        assert_eq!(
            ask(&mut u, 3, 2, 94, at + ms(1)),
            Some(BlockKey { piece: 7, block: 1 })
        );
    }
    #[test]
    fn a_request_far_behind_its_turn_is_late_although_its_peer_still_delivers() {
        // Calm. Peer 1 was fast when it took the piece and has since
        // collapsed: it still sends something now and then, so it is never
        // silent for long, but what it was asked for is far overdue.
        let mut u = book(&[7, 8], 2, Calm, 1, 4);
        let t = Instant::now();
        teach(&mut u, 1, MIB, t);
        for inflight in 0..4 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        teach(&mut u, 2, MIB, t);
        for i in 1..=4 {
            u.note_arrival(peer(1), 1024, 4, t + ms(300 * i));
        }
        // Expected within a few hundredths of a second, they are 1.25 s old.
        assert_eq!(
            ask(&mut u, 2, 1, 0, t + ms(1250)),
            Some(BlockKey { piece: 7, block: 0 })
        );
        assert_eq!(u.stats().raced_blocks, 1);
    }
    #[test]
    fn a_burst_does_not_inflate_a_peers_speed() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        ask(&mut u, 1, 0, 0, t).unwrap();
        let truth = 256.0 * 1024.0;
        steady(&mut u, 1, 256 * 1024, t, t + ms(4000), 5);
        let before = u.peer_speed(peer(1)).unwrap();
        assert!((0.9 * truth..1.1 * truth).contains(&before), "{before}");
        // Nothing is handled for 1.2 s, then the twenty blocks that piled up
        // are handled within four milliseconds.
        let burst = t + ms(5200);
        for i in 0..20 {
            u.note_arrival(peer(1), 16384, 5, burst + Duration::from_micros(200 * i));
        }
        let after = u.peer_speed(peer(1)).unwrap();
        assert!(after < 2.0 * truth, "{after}");
    }
    #[test]
    fn a_peer_that_delivers_in_bursts_is_measured_by_its_average() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        ask(&mut u, 1, 0, 0, t).unwrap();
        // 32 blocks at once every two seconds: 256 KiB/s.
        let truth = 256.0 * 1024.0;
        for cycle in 1..=10u64 {
            let at = t + ms(2000 * cycle);
            for i in 0..32 {
                u.note_arrival(peer(1), 16384, 5, at + Duration::from_micros(100 * i));
            }
            let speed = u.peer_speed(peer(1)).unwrap();
            assert!((0.5 * truth..2.0 * truth).contains(&speed), "cycle {cycle}: {speed}");
        }
    }
    #[test]
    fn an_unproven_peer_is_tried_on_the_last_blocks_while_proven_peers_do_the_first() {
        let mut u = book(&[7, 8], 2, Starving, 1, 4);
        let t = Instant::now();
        teach(&mut u, 1, MIB, t);
        assert_eq!(ask(&mut u, 1, 0, 0, t), Some(BlockKey { piece: 7, block: 0 }));
        // Peer 2 has shown nothing yet: what it is tried on is what the
        // player needs last, so that a peer that never delivers holds up
        // nothing the player is waiting for.
        assert_eq!(ask(&mut u, 2, 1, 0, t), Some(BlockKey { piece: 8, block: 3 }));
        assert_eq!(ask(&mut u, 2, 1, 1, t), Some(BlockKey { piece: 8, block: 2 }));
        assert!(ask(&mut u, 2, 1, 2, t).is_none());
        // The proven peer goes on in playback order.
        assert_eq!(ask(&mut u, 1, 0, 1, t), Some(BlockKey { piece: 7, block: 1 }));
    }
    #[test]
    fn a_lost_block_is_asked_again_on_its_own_tunnel_when_no_other_takes_it() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 4, t);
        teach(&mut u, 3, 64 * MIB, t);
        // Peer 3 shares the silent peer's tunnel. Other tunnels are alive,
        // but none of their peers has this piece. They get the first refusal,
        assert!(ask(&mut u, 3, 0, 0, t + ms(5100)).is_none());
        // and a second later the block is asked again where it was lost.
        assert_eq!(
            ask(&mut u, 3, 0, 0, t + ms(6200)),
            Some(BlockKey { piece: 7, block: 0 })
        );
        assert_eq!(u.stats().timed_out_blocks, 1);
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn a_peer_that_went_silent_and_lost_everything_is_back_on_trial() {
        let mut u = book(&[7, 8], 2, Calm, 1, 4);
        let t = Instant::now();
        // Peer 1 took the first piece and went silent.
        teach(&mut u, 1, MIB, t);
        for inflight in 0..4 {
            assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
        }
        // Peer 2 was asked for all of it again, and delivered.
        teach(&mut u, 2, MIB, t);
        let at = t + ms(1100);
        steady(&mut u, 2, MIB.into(), t, at, 1);
        for _ in 0..4 {
            let b = ask(&mut u, 2, 1, 1, at).unwrap();
            assert_eq!(b.piece, 7);
            assert_eq!(u.arrive(peer(2), b, 16384, at), Arrival::Keep(vec![peer(1)]));
        }
        // Nothing is asked of peer 1 any more, and it asks again. Its old
        // speed counts for nothing: it gets what a peer that has shown
        // nothing gets, the blocks the player needs last, two of them.
        let again = at + ms(10);
        assert_eq!(ask(&mut u, 1, 0, 0, again), Some(BlockKey { piece: 8, block: 3 }));
        assert_eq!(ask(&mut u, 1, 0, 1, again), Some(BlockKey { piece: 8, block: 2 }));
        assert!(ask(&mut u, 1, 0, 2, again).is_none());
        assert_eq!(u.peer_speed(peer(1)), None);
    }
    #[test]
    fn a_peer_that_lost_a_race_by_a_moment_keeps_its_speed() {
        let mut u = book(&[7, 8], 2, Starving, 1, 1);
        let t = Instant::now();
        teach(&mut u, 1, MIB, t);
        teach(&mut u, 2, MIB, t);
        let b = ask(&mut u, 1, 0, 0, t).unwrap();
        // Raced by peer 2, which wins.
        let at = t + ms(400);
        u.note_arrival(peer(1), 0, 1, at - ms(10));
        assert_eq!(ask(&mut u, 2, 1, 0, at), Some(b));
        assert_eq!(u.arrive(peer(2), b, 16384, at), Arrival::Keep(vec![peer(1)]));
        // Peer 1 had been delivering until just now: it is not on trial.
        assert_eq!(ask(&mut u, 1, 0, 0, at + ms(5)), Some(BlockKey { piece: 8, block: 0 }));
        assert!(u.peer_speed(peer(1)).is_some());
    }
    #[test]
    fn with_no_proven_peer_delivering_an_unproven_one_takes_the_first_block() {
        let mut u = book(&[7, 8], 2, Starving, 1, 4);
        let t = Instant::now();
        // The only peer that ever delivered has been silent for a while.
        teach(&mut u, 1, MIB, t);
        let later = t + ms(1500);
        assert_eq!(ask(&mut u, 2, 1, 0, later), Some(BlockKey { piece: 7, block: 0 }));
    }
    #[test]
    fn the_only_peer_holding_requests_goes_silent_and_another_takes_over() {
        // Peer 1 holds everything that is outstanding and goes silent.
        // Nothing arrives from anyone from then on: peer 2, on another
        // tunnel, is healthy and has nothing to do. The silence is peer 1's
        // own, and peer 2 must be given its blocks, at every level and
        // whether or not peer 2 has shown its speed. (A clock that ran only
        // while the swarm was heard from stood still here: a stream froze
        // for ten seconds and more where it had frozen for one or two.)
        for (urgency, by_ms) in [(Calm, 2200), (Short, 1700), (Starving, 1200)] {
            for proven in [true, false] {
                let mut u = book(&[7], 1, urgency, 1, 4);
                let t = Instant::now();
                teach(&mut u, 1, MIB, t);
                if proven {
                    teach(&mut u, 2, MIB, t);
                }
                for inflight in 0..4 {
                    assert_eq!(u.next_block(peer(1), TunnelId(0), |_| true, 4, inflight, t).unwrap().piece, 7);
                }
                let at = t + ms(by_ms);
                assert_eq!(
                    u.next_block(peer(2), TunnelId(1), |_| true, 4, 0, at),
                    Some(BlockKey { piece: 7, block: 0 }),
                    "{urgency:?}, proven: {proven}"
                );
            }
        }
    }
    #[test]
    fn requests_lost_all_at_once_are_given_up_at_a_bounded_rate() {
        // All of a device's circuits go through the same few guards and can
        // stall together. Then every outstanding request looks lost at the
        // same moment. Given up all at once, 803 blocks in one measured
        // run, they were asked again of peers that were just as stalled, and
        // both copies arrived when the stall ended. At most 64 a second are
        // given up for nothing; beyond that a repeat is paid for like any
        // other.
        let mut u = book(&[7], 1, Calm, 1, 200);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 200, t);
        let later = t + ms(5100);
        teach(&mut u, 2, 64 * MIB, later);
        let mut asked = 0;
        while ask(&mut u, 2, 1, asked, later).is_some() {
            asked += 1;
        }
        // 64 for nothing, and what the budget pays for: 16 to start with and
        // a tenth of the 200 first requests.
        assert_eq!((u.stats().timed_out_blocks, u.stats().raced_blocks), (64, 36));
        // A second on, another 64.
        let again = later + ms(1000);
        while ask(&mut u, 2, 1, asked, again).is_some() {
            asked += 1;
        }
        assert_eq!(u.stats().timed_out_blocks, 128);
    }
    #[test]
    fn a_request_that_is_lost_is_not_a_copy() {
        // Peer 1 took the block and choked us: its request is gone. Peer 2
        // took it over and went silent. Peer 3 must not have to wait until
        // peer 2's request is lost as well, as if two copies were on their
        // way: one is.
        let mut u = book(&[7], 1, Calm, 1, 1);
        let t = Instant::now();
        fast_peer_takes_all(&mut u, 1, t);
        u.choked(peer(1), t);
        teach(&mut u, 2, 64 * MIB, t);
        teach(&mut u, 3, 64 * MIB, t);
        let only = BlockKey { piece: 7, block: 0 };
        assert_eq!(ask(&mut u, 2, 1, 0, t + ms(1100)), Some(only));
        assert_eq!(u.stats().timed_out_blocks, 1);
        assert_eq!(ask(&mut u, 3, 2, 0, t + ms(2300)), Some(only));
        assert_eq!(u.stats().raced_blocks, 1);
    }

    /// A peer some way off: what it is asked arrives `lag` after it has
    /// sent it, and it sends one block every `per_block` at most.
    struct Far {
        p: u16,
        tunnel: u32,
        lag: Duration,
        per_block: Duration,
        /// Asked and not yet answered, with the moment each answer arrives.
        pending: std::collections::VecDeque<(BlockKey, Instant)>,
        /// When it will have sent everything it has been asked for.
        sent: Instant,
    }
    impl Far {
        fn new(p: u16, tunnel: u32, lag: Duration, bytes_per_s: u64, now: Instant) -> Far {
            Far {
                p,
                tunnel,
                lag,
                per_block: Duration::from_micros(16384 * 1_000_000 / bytes_per_s),
                pending: Default::default(),
                sent: now,
            }
        }
        /// Asks for everything the scheduler gives it at `now`.
        fn ask_all(&mut self, u: &mut Urgent, now: Instant) -> usize {
            self.ask_up_to(u, now, usize::MAX)
        }
        /// Asks for what the scheduler gives it at `now`, `most` blocks at
        /// most.
        fn ask_up_to(&mut self, u: &mut Urgent, now: Instant, most: usize) -> usize {
            let mut asked = 0;
            while asked < most
                && let Some(key) = ask(u, self.p, self.tunnel, self.pending.len(), now)
            {
                self.sent = self.sent.max(now) + self.per_block;
                self.pending.push_back((key, self.sent + self.lag));
                asked += 1;
            }
            asked
        }
        /// Takes every answer that arrives up to `until`, asking again after
        /// each. Returns how many blocks it asked for.
        fn run(&mut self, u: &mut Urgent, until: Instant) -> usize {
            self.take(u, until, true)
        }
        /// Takes every answer that arrives up to `until` and asks for
        /// nothing more.
        fn deliver(&mut self, u: &mut Urgent, until: Instant) {
            self.take(u, until, false);
        }
        fn take(&mut self, u: &mut Urgent, until: Instant, ask_again: bool) -> usize {
            let mut asked = 0;
            while let Some(&(key, at)) = self.pending.front() {
                if at > until {
                    break;
                }
                self.pending.pop_front();
                u.note_arrival(peer(self.p), 16384, self.pending.len(), at);
                assert!(matches!(u.arrive(peer(self.p), key, 16384, at), Arrival::Keep(_)));
                if ask_again {
                    asked += self.ask_all(u, at);
                }
            }
            asked
        }
    }
    fn pieces(n: u32) -> Vec<u32> {
        (0..n).collect()
    }
    #[test]
    fn a_peer_far_away_is_asked_for_more_with_every_round_trip() {
        // Starving, and the only peer is a second and a half away with
        // capacity to spare. Asked two blocks, it shows two blocks per round
        // trip: that is how far it is, not how slow.
        let mut u = book(&pieces(16), 16, Starving, 1, 64);
        let t = Instant::now();
        let mut far = Far::new(1, 0, ms(1500), 64 << 20, t);
        let mut asked = vec![far.ask_all(&mut u, t)];
        for round in 1..=3 {
            asked.push(far.run(&mut u, t + ms(1500 * round + 100)));
        }
        // (Two blocks per round trip also reads as a block that takes a
        // while to send, which is not distance: the first steps are short
        // of doubling.)
        assert_eq!(asked[0], 2);
        assert!(asked.windows(2).all(|w| w[1] > w[0]) && asked[3] >= 8, "{asked:?}");
    }
    #[test]
    fn a_peer_far_away_that_cannot_keep_up_holds_twice_its_round_trip() {
        // The same distance, and 256 KiB/s at most: 16 blocks a second. Its
        // round trip, as an answer shows it, is 1.5 s and the sending of one
        // block; twice that at its speed is 50 blocks.
        let mut u = book(&pieces(16), 16, Starving, 1, 64);
        let t = Instant::now();
        let mut far = Far::new(1, 0, ms(1500), 256 << 10, t);
        far.ask_all(&mut u, t);
        let mut most = 0;
        for step in 1..=300 {
            far.run(&mut u, t + ms(100 * step));
            most = most.max(far.pending.len());
        }
        assert!((44..=50).contains(&most), "{most}");
    }
    #[test]
    fn a_slow_peer_nearby_holds_what_it_held_before_its_round_trip_was_known() {
        // 16 KiB/s, a tenth of a second away: every answer takes a second
        // because the block takes that long to send. That is not distance,
        // and a starving stream gives it one block at a time, as it did.
        let mut u = book(&pieces(4), 4, Starving, 1, 64);
        let t = Instant::now();
        let mut slow = Far::new(1, 0, ms(100), 16384, t);
        assert_eq!(slow.ask_all(&mut u, t), 2);
        let mut most = 0;
        for step in 1..=200 {
            slow.run(&mut u, t + ms(100 * step));
            if step > 50 {
                most = most.max(slow.pending.len());
            }
        }
        assert_eq!(most, 1);
    }
    /// Peer 1 on tunnel 0, a second and a half away, has answered two blocks
    /// of piece 7 and has just been asked for its other two. Returns the
    /// moment of that.
    fn far_peer_holds_the_rest_of_the_first_piece(u: &mut Urgent) -> Instant {
        let t = Instant::now();
        let (a, b) = (ask(u, 1, 0, 0, t).unwrap(), ask(u, 1, 0, 1, t).unwrap());
        let at = t + ms(1500);
        u.note_arrival(peer(1), 16384, 1, at);
        assert!(matches!(u.arrive(peer(1), a, 16384, at), Arrival::Keep(_)));
        u.note_arrival(peer(1), 16384, 0, at);
        assert!(matches!(u.arrive(peer(1), b, 16384, at), Arrival::Keep(_)));
        assert_eq!(u.peer_lag(peer(1)), Some(ms(1500)));
        assert_eq!(ask(u, 1, 0, 0, at), Some(BlockKey { piece: 7, block: 2 }));
        assert_eq!(ask(u, 1, 0, 1, at), Some(BlockKey { piece: 7, block: 3 }));
        at
    }
    #[test]
    fn an_answer_is_not_late_before_it_could_have_arrived() {
        let mut u = book(&[7, 8], 2, Starving, 1, 4);
        let asked = far_peer_holds_the_rest_of_the_first_piece(&mut u);
        // Peer 2, proven and with room, on another tunnel. 1.2 s on, peer 1
        // has been silent for longer than its usual gap between blocks, and
        // its answer cannot be here yet: no copy, a first request.
        teach(&mut u, 2, MIB, asked);
        assert_eq!(
            ask(&mut u, 2, 1, 0, asked + ms(1200)),
            Some(BlockKey { piece: 8, block: 0 })
        );
        assert_eq!(u.stats().raced_blocks, 0);
        u.note_arrival(peer(2), 16384, 0, asked + ms(1250));
        u.arrive(peer(2), BlockKey { piece: 8, block: 0 }, 16384, asked + ms(1250));
        // A second and more past the round trip, with nothing from peer 1.
        assert_eq!(
            ask(&mut u, 2, 1, 0, asked + ms(2700)),
            Some(BlockKey { piece: 7, block: 2 })
        );
        assert_eq!(u.stats().raced_blocks, 1);
    }
    #[test]
    fn a_peer_whose_requests_were_taken_away_within_its_round_trip_keeps_its_speed() {
        let mut u = book(&[7, 8, 9], 3, Starving, 1, 4);
        let asked = far_peer_holds_the_rest_of_the_first_piece(&mut u);
        // The window moves on 1.2 s later: nothing is asked of it any more,
        // and nothing it was asked could have been answered yet.
        u.retain(|p| p != 7, asked + ms(1200));
        assert_eq!(
            ask(&mut u, 1, 0, 0, asked + ms(1200)),
            Some(BlockKey { piece: 8, block: 0 })
        );
        assert!(u.peer_speed(peer(1)).is_some());
        // Its next request is taken away too. Silent for its round trip and
        // long after, with nothing to show, it is back on trial.
        u.retain(|p| p != 8, asked + ms(1300));
        ask(&mut u, 1, 0, 0, asked + ms(6000));
        assert!(u.peer_speed(peer(1)).is_none());
    }
    #[test]
    fn a_round_trip_is_not_learned_from_the_answer_to_an_earlier_request() {
        let mut u = book(&[7], 1, Calm, 1, 4);
        let t = Instant::now();
        let first = ask(&mut u, 1, 0, 0, t).unwrap();
        // The piece leaves the schedule and comes back; the peer is asked
        // for the same block again, and the answer to the first request
        // arrives a moment later.
        u.replace(cfg(&[], 0, Calm, 1), BTreeMap::new(), t + ms(900));
        u.replace(cfg(&[7], 1, Calm, 1), [(7, vec![16384; 4])].into(), t + ms(950));
        assert_eq!(ask(&mut u, 1, 0, 1, t + ms(1000)), Some(first));
        u.note_arrival(peer(1), 16384, 0, t + ms(1010));
        assert!(matches!(u.arrive(peer(1), first, 16384, t + ms(1010)), Arrival::Keep(_)));
        assert_eq!(u.peer_lag(peer(1)), None);
    }

    #[test]
    fn while_starving_the_piece_the_player_waits_for_is_raced_early_and_the_rest_when_due() {
        // Peer 1 delivers four blocks a second and holds two pieces of three
        // blocks: the last of them is a second and a half away, and that is
        // when it is expected. Nothing is left to ask for.
        let mut u = book(&[7, 8], 2, Starving, 1, 3);
        let t = Instant::now();
        teach(&mut u, 1, 64 * 1024, t);
        for inflight in 0..6 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
        }
        teach(&mut u, 2, 64 * MIB, t);
        // 400 ms on, peer 1 still delivering. The player waits for piece 7:
        // all of it is raced, due or not (its second and third blocks are
        // expected at 500 and 750 ms). Piece 8 is not what the player waits
        // for and none of it is due: a copy would only be thrown away.
        let at = t + ms(400);
        u.note_arrival(peer(1), 0, 6, at - ms(10));
        let got: Vec<_> = (0..3).map(|n| ask(&mut u, 2, 1, n, at).unwrap()).collect();
        assert_eq!(
            got.iter().map(|b| (b.piece, b.block)).collect::<Vec<_>>(),
            [(7, 0), (7, 1), (7, 2)]
        );
        assert!(ask(&mut u, 2, 1, 3, at).is_none());
        // At 1.1 s the first block of piece 8, expected after a second, is
        // due; the one after it is not.
        let at = t + ms(1100);
        u.note_arrival(peer(1), 0, 6, at - ms(10));
        assert_eq!(ask(&mut u, 2, 1, 3, at), Some(BlockKey { piece: 8, block: 0 }));
        assert!(ask(&mut u, 2, 1, 4, at).is_none());
    }
    #[test]
    fn while_short_a_copy_is_raced_only_when_it_would_be_there_well_before_the_first_request() {
        // Short, and the player waits for piece 7. Peer 2 is fast and
        // 300 ms away, and has delivered the first of its six blocks.
        let mut u = book(&[7, 8], 2, Short, 1, 6);
        let t0 = Instant::now();
        let first = ask(&mut u, 2, 1, 0, t0).unwrap();
        assert_eq!((first.piece, first.block), (7, 0));
        u.note_arrival(peer(2), 16384, 0, t0 + ms(300));
        assert!(matches!(u.arrive(peer(2), first, 16384, t0 + ms(300)), Arrival::Keep(_)));
        assert_eq!(u.peer_lag(peer(2)), Some(ms(300)));
        let t = t0 + ms(1000);
        teach(&mut u, 2, 64 * MIB, t);
        // Peer 1 delivers two blocks a second and takes the other five and
        // one of the next piece: expected after 0.5, 1, 1.5, 2, 2.5 and 3 s.
        teach(&mut u, 1, 32 * 1024, t);
        for inflight in 0..6 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
        }
        // Peer 2 takes what is left of the next piece, and then has
        // nothing to ask for.
        for inflight in 0..5 {
            assert_eq!(ask(&mut u, 2, 1, inflight, t).unwrap().piece, 8);
        }
        // 550 ms on, peer 1 still delivering. Its first block is due and
        // its second is 450 ms away: a copy from 300 ms away would gain
        // too little. The other three have 950 ms and more to go.
        let at = t + ms(550);
        u.note_arrival(peer(1), 0, 6, at - ms(10));
        let got: Vec<_> = (5..8).map(|n| ask(&mut u, 2, 1, n, at).unwrap()).collect();
        assert_eq!(
            got.iter().map(|b| (b.piece, b.block)).collect::<Vec<_>>(),
            [(7, 3), (7, 4), (7, 5)]
        );
        // The next piece is not the one the player waits for.
        assert!(ask(&mut u, 2, 1, 8, at).is_none());
        assert_eq!(u.stats().raced_blocks, 3);
    }
    /// Peer 1, 1.5 s away and delivering 16 blocks a second, has shown its
    /// round trip with the first two blocks of piece 7, and peer 2 is fast.
    /// Returns peer 1 and the moment both are of known speed.
    fn a_far_peer_of_known_speed(u: &mut Urgent) -> (Far, Instant) {
        let t0 = Instant::now();
        let mut far = Far::new(1, 0, ms(1500), 256 << 10, t0);
        assert_eq!(far.ask_all(u, t0), 2);
        far.deliver(u, t0 + ms(2000));
        assert_eq!(u.peer_lag(peer(1)), Some(ms(1500) + far.per_block));
        // Eight seconds of steady delivery: its speed is what it sends.
        let t = t0 + ms(10_000);
        steady(u, 1, 256 * 1024, t0 + ms(2000), t, 1);
        let speed = u.peer_speed(peer(1)).unwrap();
        assert!((0.95..1.05).contains(&(speed / 262144.0)), "{speed}");
        teach(u, 2, 64 * MIB, t);
        (far, t)
    }
    #[test]
    fn blocks_asked_together_are_due_one_after_another() {
        // Starving. Peer 2 holds the piece the player waits for. The piece
        // after it goes to peer 1 all at once: its last block cannot arrive
        // before the thirty-one ahead of it have, two seconds after the
        // first.
        let mut u = book(&[7, 8], 2, Starving, 1, 32);
        let (mut far, t) = a_far_peer_of_known_speed(&mut u);
        for inflight in 0..30 {
            assert_eq!(ask(&mut u, 2, 1, inflight, t).unwrap().piece, 7);
        }
        assert_eq!(far.ask_all(&mut u, t), 32);
        // 3.3 s on, twenty-eight of them have arrived, each when it was
        // due; the last is expected at 3.5 s. Taken to be due after one
        // round trip like the first, the four that are left would be twice
        // as old as they should be, and late. They are on time: no copy.
        far.deliver(&mut u, t + ms(3300));
        assert_eq!(far.pending.len(), 4);
        assert!(ask(&mut u, 2, 1, 30, t + ms(3300)).is_none());
        assert_eq!(u.stats().raced_blocks, 0);
    }
    #[test]
    fn when_a_far_peer_stalls_what_it_was_asked_long_ago_is_late_at_once() {
        let mut u = book(&[7], 1, Starving, 1, 32);
        let (mut far, t) = a_far_peer_of_known_speed(&mut u);
        assert_eq!(far.ask_up_to(&mut u, t, 20), 20);
        // It delivers eight on time, the last of them two seconds after it
        // was asked, and then nothing.
        far.deliver(&mut u, t + ms(2050));
        assert_eq!(far.pending.len(), 12);
        let last = t + ms(1500) + far.per_block * 8;
        // 400 ms of silence: more than twice its usual gap, and more than
        // the 300 ms a starving stream waits. Everything it still holds was
        // due before its last answer came, so nothing is waiting on its
        // round trip any more: late now, not after half a round trip more.
        // A late block comes before the blocks nobody has been asked for.
        assert_eq!(
            ask(&mut u, 2, 1, 0, last + ms(400)),
            Some(BlockKey { piece: 7, block: 10 })
        );
    }
    #[test]
    fn a_far_request_in_a_long_queue_is_not_overdue_at_the_timeout() {
        // Calm, and nothing here is near. Peer 1 delivers four blocks a
        // second and was given three seconds of work: its twelfth block is
        // expected after three seconds. It then slows to a crawl without
        // going silent.
        let mut u = book(&[7], 0, Calm, 1, 64);
        let t = Instant::now();
        teach(&mut u, 1, 64 * 1024, t);
        for inflight in 0..12 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
        }
        assert!(ask(&mut u, 1, 0, 12, t).is_none());
        teach(&mut u, 2, 64 * MIB, t);
        for i in 1..=10 {
            u.note_arrival(peer(1), 1024, 12, t + ms(500 * i));
        }
        // 5.1 s on. The first five blocks, expected within 1.25 s, have
        // taken four times as long as they should: those are asked again.
        // The others are no more overdue than a slow queue makes them, and
        // peer 2 goes on with first requests.
        let at = t + ms(5100);
        let got: Vec<_> = (0..8).map(|n| ask(&mut u, 2, 1, n, at).unwrap().block).collect();
        assert_eq!(got, [0, 1, 2, 3, 4, 12, 13, 14]);
        assert_eq!(u.stats().raced_blocks, 5);
    }

    #[test]
    fn a_peer_however_far_holds_no_more_than_three_seconds_of_its_speed() {
        // Calm. 2.5 s away and 256 KiB/s at most, 16 blocks a second: twice
        // its round trip would be five seconds of work, and the last of it
        // would come back as old as the timeout.
        let mut u = book(&pieces(16), 16, Calm, 1, 64);
        let t = Instant::now();
        let mut far = Far::new(1, 0, ms(2500), 256 << 10, t);
        far.ask_all(&mut u, t);
        let mut most = 0;
        for step in 1..=400 {
            far.run(&mut u, t + ms(100 * step));
            most = most.max(far.pending.len());
        }
        assert!((40..=50).contains(&most), "{most}");
    }

    /// Piece 7 is the near zone, piece 90 is pinned (the tail of the file),
    /// piece 8 is the rest of the read-ahead.
    fn with_a_pinned_piece(urgency: Urgency) -> Urgent {
        let pieces = [7, 90, 8];
        Urgent::new(
            UrgentConfig {
                pinned: 1,
                ..cfg(&pieces, 1, urgency, 1)
            },
            pieces.iter().map(|p| (*p, vec![16384; 4])).collect(),
        )
    }
    #[test]
    fn pinned_pieces_are_fetched_with_what_peers_have_to_spare_whatever_the_urgency() {
        // A player reads the end of the file when it opens it. If the tail
        // waited for the stream to be calm, every start would pay for a seek.
        for urgency in [Starving, Short, Calm] {
            let mut u = with_a_pinned_piece(urgency);
            let t = Instant::now();
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            // Nothing of the near zone is left to ask for. A fast peer has
            // room to spare: the pinned piece is next, even while starving.
            for inflight in 4..8 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 90, "{urgency:?}");
            }
            // And the rest of the read-ahead is what it was: not for a
            // stream that is starving.
            assert_eq!(
                ask(&mut u, 1, 0, 8, t).map(|b| b.piece),
                (urgency != Starving).then_some(8),
                "{urgency:?}"
            );
        }
    }
    #[test]
    fn pinned_pieces_never_take_room_that_a_stream_behind_needs() {
        // 16 KiB/s with one request out: one more would be two seconds of
        // queue, which is not room to spare.
        for (urgency, taken) in [(Starving, false), (Short, false), (Calm, true)] {
            let mut u = with_a_pinned_piece(urgency);
            let t = Instant::now();
            teach(&mut u, 1, 64 * MIB, t);
            for inflight in 0..4 {
                assert_eq!(ask(&mut u, 1, 0, inflight, t).unwrap().piece, 7);
            }
            teach(&mut u, 2, 16384, t);
            assert_eq!(ask(&mut u, 2, 1, 1, t).map(|b| b.piece), taken.then_some(90), "{urgency:?}");
        }
    }
    #[test]
    fn a_pinned_block_whose_peer_died_is_asked_again_while_the_stream_is_behind() {
        let mut u = with_a_pinned_piece(Starving);
        let t = Instant::now();
        teach(&mut u, 1, 64 * MIB, t);
        for inflight in 0..8 {
            assert!(ask(&mut u, 1, 0, inflight, t).is_some());
        }
        // Peer 1 is never heard from again. Its near-zone blocks are late
        // within a second; its pinned blocks are lost after the timeout, and
        // are asked again although the stream is starving.
        teach(&mut u, 2, 64 * MIB, t + ms(5000));
        let got: Vec<_> = (0..8).map(|n| ask(&mut u, 2, 1, n, t + ms(5100)).unwrap().piece).collect();
        assert_eq!(got, [7, 7, 7, 7, 90, 90, 90, 90]);
    }
    #[test]
    fn dropping_pieces_keeps_the_pinned_zone_on_the_pieces_that_stay() {
        let mut u = with_a_pinned_piece(Calm);
        u.retain(|p| p != 7, Instant::now());
        assert_eq!(u.ids(), vec![90, 8]);
        assert_eq!((u.near(), u.pinned()), (0, 1));
        u.retain(|p| p != 90, Instant::now());
        assert_eq!((u.ids(), u.near(), u.pinned()), (vec![8], 0, 0));
    }

    #[test]
    fn while_calm_a_near_request_in_a_long_queue_is_not_late_at_the_timeout() {
        // A player that fills its own buffer reads at the far end of what is
        // held: everything it waits for is "near", and the stream is calm
        // because of what the player already has. Peer 1 delivers four
        // blocks a second and holds three seconds of work, then slows to a
        // crawl without going silent.
        let slowed = |urgency| {
            let mut u = book(&[7], 1, urgency, 1, 64);
            let t = Instant::now();
            teach(&mut u, 1, 64 * 1024, t);
            for inflight in 0..12 {
                assert!(ask(&mut u, 1, 0, inflight, t).is_some(), "block {inflight}");
            }
            teach(&mut u, 2, 64 * MIB, t);
            for i in 1..=10 {
                u.note_arrival(peer(1), 1024, 12, t + ms(500 * i));
            }
            let at = t + ms(5100);
            (0..8).map(|n| ask(&mut u, 2, 1, n, at).unwrap().block).collect::<Vec<_>>()
        };
        // 5.1 s on, calm: the first five blocks, expected within 1.25 s,
        // have taken four times as long as they should and are asked again.
        // The others are five seconds old and no more behind than a slow
        // queue makes them: seven in ten such copies lost to the first
        // request. Peer 2 goes on with first requests.
        assert_eq!(slowed(Calm), [0, 1, 2, 3, 4, 12, 13, 14]);
        // A stream that is short has no such patience: five seconds is late.
        assert_eq!(slowed(Short), [0, 1, 2, 3, 4, 5, 6, 7]);
    }
}
