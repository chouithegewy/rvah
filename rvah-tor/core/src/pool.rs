//! Relative tunnel rating and pool sizing, with no networking or wall-clock reads.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
/// How long nothing is opened after a step that did not help. It doubles
/// with every further step in a row that did not, five times at most: a
/// device that is itself the limit gains nothing from more tunnels, and a
/// swarm with nobody left gives new ones nobody.
const GROWTH_PAUSE: Duration = Duration::from_secs(60);
/// How long no tunnel is replaced after four replacements that did not
/// help.
const ROTATION_PAUSE: Duration = Duration::from_secs(300);
/// How long a film must have held its read-ahead before a pool that grew
/// goes back to the size it started with. Doubled, five times at most,
/// every time the pool has to grow again after it shrank: a film that
/// needs more than the starting pool would otherwise grow and shrink for
/// as long as it plays, with its buffer down to a few seconds each round.
const CALM_BEFORE_SHRINK: Duration = Duration::from_secs(60);
/// This many ticks in a row under nine tenths of the read-ahead end a calm
/// stretch; fewer do not. What is counted is film held without a gap, and
/// with big pieces the newest one at the far end is seconds of it.
const CALM_DIP_TICKS: u32 = 5;

#[derive(Debug, Clone, Copy)]
pub struct PoolConfig {
    pub start: u32,
    pub min_active: u32,
    pub max: u32,
}
/// 32 tunnels to start with on every device, and up to 256 while the film
/// is short and the tunnels carry peers: one peer to a tunnel, so that is
/// up to 256 peers (the owner's figure for a TV, 2026-12-07; `set_pool_max`
/// changes it). On a four-core TV (with the faster relay crypto), 32
/// delivered a fifth more than 8 and cost no more CPU per MiB.
pub fn default_pool() -> PoolConfig {
    PoolConfig {
        start: 32,
        min_active: 4,
        max: 256,
    }
}
#[derive(Debug, Clone)]
pub struct Sample {
    pub id: u32,
    pub age_s: f32,
    pub bytes_10s: u64,
    /// Peers that have answered through the tunnel.
    pub live_peers: u32,
    /// Places it holds for peers known to answer that are being dialled
    /// again: one of them is on its way.
    pub known_peers: u32,
    /// Connections that have opened and not answered yet.
    pub unanswered_peers: u32,
}
/// What the stream's limit of live peers leaves the pool to do. All are
/// false until the limit applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerRoom {
    /// The stream holds all the live peers it may: a tunnel without a peer
    /// can get none.
    pub full: bool,
    /// The tunnels already have a place for every peer the stream may hold:
    /// more tunnels would add none.
    pub placed: bool,
    /// The stream may hold one peer for every tunnel it has: its limit
    /// follows the pool, and a new tunnel brings a place with it.
    pub follows: bool,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Open(u32),
    Eject(Vec<u32>),
    ReplaceAll,
    Dead,
}
struct Rated {
    last_window: Instant,
    weak: u8,
    history: VecDeque<u64>,
    refilled: Instant,
    replacement: Option<(u64, Instant)>,
    seen_data: bool,
}
pub struct Pool {
    cfg: PoolConfig,
    start: Option<Instant>,
    startup_done: bool,
    last_progress: Option<Instant>,
    rung: usize,
    total: u64,
    totals: Option<HashMap<u32, u64>>,
    rated: HashMap<u32, Rated>,
    pending: VecDeque<(u64, Instant)>,
    outcomes: VecDeque<bool>,
    /// No tunnel is replaced before this: the last four replacements did
    /// no better than what they replaced.
    rotation_paused_until: Option<Instant>,
    ejected: u32,
    behind_since: Option<Instant>,
    growth: Option<(Instant, u64, HashSet<u32>)>,
    /// No step is taken before this: the last one did not help.
    growth_paused_until: Option<Instant>,
    /// Steps in a row that did not help.
    growth_failures: u32,
    /// Since when the film has held its read-ahead without a break.
    calm_since: Option<Instant>,
    /// Ticks in a row under nine tenths of the read-ahead.
    below_calm: u32,
    /// The calm it takes before the pool shrinks.
    calm_needed: Duration,
    /// The pool has shrunk since it last grew.
    shrunk: bool,
}
impl Pool {
    pub fn new(cfg: PoolConfig) -> Self {
        Self {
            cfg,
            start: None,
            startup_done: false,
            last_progress: None,
            rung: 0,
            total: 0,
            totals: None,
            rated: HashMap::new(),
            pending: VecDeque::new(),
            outcomes: VecDeque::new(),
            rotation_paused_until: None,
            ejected: 0,
            behind_since: None,
            growth: None,
            growth_paused_until: None,
            growth_failures: 0,
            calm_since: None,
            below_calm: 0,
            calm_needed: CALM_BEFORE_SHRINK,
            shrunk: false,
        }
    }
    /// A rolling ten-second rate cannot prove cumulative silence. The engine
    /// supplies authoritative monotonically increasing counters separately.
    pub fn observe_totals(&mut self, totals: &[(u32, u64)]) {
        self.totals = Some(totals.iter().copied().collect());
    }
    pub fn ejected(&self) -> u32 {
        self.ejected
    }
    /// The start-up is over: the stream became ready, or fifteen seconds
    /// have passed since the tunnels were opened.
    pub fn started(&self) -> bool {
        self.startup_done
    }
    fn eject(&mut self, ids: Vec<u32>, now: Instant, replace: bool) -> Vec<Action> {
        if ids.is_empty() {
            return vec![];
        }
        for id in &ids {
            if let Some(r) = self.rated.remove(id)
                && replace
            {
                self.pending.push_back((r.history.iter().sum(), now));
            }
        }
        self.ejected += ids.len() as u32;
        let n = ids.len() as u32;
        let mut actions = vec![Action::Eject(ids)];
        if replace {
            actions.push(Action::Open(n));
        }
        actions
    }
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        now: Instant,
        tunnels: &[Sample],
        buffered_s: f32,
        player_buffer_s: f32,
        read_ahead_target_s: f32,
        arrival_bps: u64,
        ready: bool,
        spare_work: bool,
        peers: PeerRoom,
    ) -> Vec<Action> {
        let Some(start) = self.start else {
            self.start = Some(now);
            self.last_progress = Some(now);
            return vec![Action::Open(self.cfg.start)];
        };
        let ids: HashSet<u32> = tunnels.iter().map(|s| s.id).collect();
        self.rated.retain(|id, _| ids.contains(id));
        // Calm: the film holds nine tenths of its read-ahead, a dip of a
        // few ticks apart. Kept on every tick, also on one that ends early
        // with something else to do.
        if player_buffer_s >= read_ahead_target_s * 0.9 {
            self.below_calm = 0;
            self.calm_since.get_or_insert(now);
        } else {
            self.below_calm += 1;
            if self.below_calm >= CALM_DIP_TICKS || player_buffer_s < read_ahead_target_s / 2.0 {
                self.calm_since = None;
            }
        }
        let mut progress = false;
        if let Some(totals) = &self.totals {
            let total = totals.values().copied().sum::<u64>();
            progress = total > self.total;
            self.total = total;
        }
        for s in tunnels {
            let r = self.rated.entry(s.id).or_insert_with(|| {
                let replacement = self.pending.pop_front();
                let age = if s.age_s.is_finite() {
                    s.age_s.max(0.0)
                } else {
                    0.0
                };
                Rated {
                    last_window: start.max(
                        now.checked_sub(Duration::from_secs_f32(age.clamp(0.0, 10.0)))
                            .unwrap_or(now),
                    ),
                    weak: 0,
                    history: VecDeque::new(),
                    refilled: replacement.map(|(_, time)| time).unwrap_or_else(|| {
                        now.checked_sub(Duration::from_secs_f32(age)).unwrap_or(now)
                    }),
                    replacement,
                    seen_data: false,
                }
            });
            let delivered = self
                .totals
                .as_ref()
                .and_then(|m| m.get(&s.id))
                .copied()
                .unwrap_or(s.bytes_10s);
            r.seen_data |= delivered > 0;
            if self.totals.is_none() && s.bytes_10s > 0 {
                progress = true;
            }
        }
        // A full window deliberately has no requests outstanding.
        if progress || buffered_s >= read_ahead_target_s {
            self.last_progress = Some(now);
            self.rung = 0;
        }
        let waits = [15, 15, 30, 60];
        if now.duration_since(self.last_progress.unwrap_or(start))
            >= Duration::from_secs(waits[self.rung.min(3)])
        {
            self.last_progress = Some(now);
            self.rung += 1;
            if self.rung >= 4 {
                return vec![Action::Dead];
            }
            self.rated.clear();
            self.pending.clear();
            self.growth = None;
            return vec![Action::ReplaceAll];
        }
        if !self.startup_done && (ready || now.duration_since(start) >= Duration::from_secs(15)) {
            self.startup_done = true;
            // Behind is counted from here for growth: a stream that was not
            // ready all through its start would otherwise grow in this very
            // tick, and the step be judged before the peers let go now are
            // back.
            self.behind_since = None;
            // A tunnel with a connected peer stays, whatever it has brought
            // so far: the peer answered through it.
            let zeros = tunnels
                .iter()
                .filter(|s| !self.rated[&s.id].seen_data && s.live_peers == 0 && s.known_peers == 0)
                .map(|s| s.id)
                .collect();
            let actions = self.eject(zeros, now, true);
            if !actions.is_empty() {
                return actions;
            }
        }
        let mut weak = Vec::new();
        let best = tunnels.iter().max_by_key(|s| s.bytes_10s).map(|s| s.id);
        // Tunnels are compared only while the stream wants more than it
        // gets. With a full read-ahead the scheduler hands the little there
        // is to the fastest peers: a tunnel that got nothing was not asked.
        // Tunnels fetching for the cache are all being offered work too.
        let wanting = spare_work || buffered_s < read_ahead_target_s * 0.9;
        // A tunnel without a peer, in a stream that holds all the peers it
        // may, can get none: its silence says nothing about its circuit. It
        // is not weak, it is not what the others are measured against, and
        // as a replacement it has not failed.
        let idle = |s: &Sample| peers.full && s.live_peers == 0;
        for s in tunnels {
            let r = self.rated.get_mut(&s.id).expect("rated above");
            if now.duration_since(r.last_window) < Duration::from_secs(10) {
                continue;
            }
            r.last_window = now;
            if !wanting || idle(s) {
                continue;
            }
            r.history.push_back(s.bytes_10s);
            if r.history.len() > 3 {
                r.history.pop_front();
            }
            if let Some((baseline, since)) = r.replacement
                && now.duration_since(since) >= Duration::from_secs(30)
            {
                self.outcomes
                    .push_back(r.history.iter().sum::<u64>() <= baseline);
                if self.outcomes.len() > 4 {
                    self.outcomes.pop_front();
                }
                // Four in a row that did no better: no more for a while.
                // (It once stopped for the rest of the stream, and a path
                // that went dead afterwards was never replaced.)
                if self.outcomes.len() == 4 && self.outcomes.iter().all(|v| *v) {
                    self.rotation_paused_until = Some(now + ROTATION_PAUSE);
                    self.outcomes.clear();
                }
                r.replacement = None;
            }
            let mut others: Vec<_> = tunnels
                .iter()
                .filter(|other| other.id != s.id && !idle(other))
                .map(|other| other.bytes_10s)
                .collect();
            others.sort_unstable();
            let median = others.get(others.len() / 2).copied().unwrap_or(0);
            if u128::from(s.bytes_10s) * 4 < u128::from(median) && s.age_s >= 15.0 {
                r.weak = r.weak.saturating_add(1);
            } else {
                r.weak = 0;
            }
            // A tunnel is replaced when it carries no peer, or when its peer
            // has brought nothing at all in this window. One whose peer
            // delivers stays, however slowly: more tunnels are opened
            // instead when the film is short.
            if r.weak >= 3
                && (s.live_peers == 0 || s.bytes_10s == 0)
                // A peer known to answer is being dialled through it.
                && s.known_peers == 0
                && Some(s.id) != best
                && now.duration_since(r.refilled) >= Duration::from_secs(20)
            {
                weak.push((s.bytes_10s, s.id));
            }
        }
        let rotation_paused = self.rotation_paused_until.is_some_and(|until| now < until);
        if self.startup_done && !rotation_paused && !weak.is_empty() {
            weak.sort_unstable();
            weak.truncate((tunnels.len() / 4).max(1));
            return self.eject(weak.into_iter().map(|(_, id)| id).collect(), now, true);
        }
        // (A full read-ahead closes none of the tunnels the pool started
        // with. It once closed all but `min_active` after a minute of it; a
        // film that then needed more had those few and grew back fifteen
        // seconds at a time. What a pool that grew gives back is further
        // down.)
        if let Some((since, baseline, old)) = &self.growth
            && now.duration_since(*since) >= Duration::from_secs(15)
        {
            let failed = (*baseline == 0 && arrival_bps == 0)
                || u128::from(arrival_bps) * 10 < u128::from(*baseline) * 11;
            let old = old.clone();
            self.growth = None;
            if failed {
                // The step did not help. Its tunnels that got a peer stay;
                // those that got none are closed, and nothing more is
                // opened for a minute. (Growth once stopped for the rest of
                // the stream, and the step's tunnels were closed with their
                // peers.)
                self.growth_failures += 1;
                self.growth_paused_until =
                    Some(now + GROWTH_PAUSE * 2u32.pow(self.growth_failures.min(5) - 1));
                let spare = tunnels.len().saturating_sub(self.cfg.min_active as usize);
                // (Nor one a peer is on its way to: a place held for a peer
                // that is being dialled again, a connection that has not
                // answered yet. Peers moved to the step's tunnels were
                // stranded when those were closed.)
                let ids: Vec<u32> = tunnels
                    .iter()
                    .filter(|s| {
                        !old.contains(&s.id)
                            && s.live_peers == 0
                            && s.known_peers == 0
                            && s.unanswered_peers == 0
                    })
                    .map(|s| s.id)
                    .take(spare)
                    .collect();
                return self.eject(ids, now, false);
            }
            self.growth_failures = 0;
        }
        // The pool grows for a stream that is short of film: with less in
        // hand (ready behind its read position, and already taken by the
        // player) than half its read-ahead. A stream that holds its
        // read-ahead asks for nothing until the player has taken some, so
        // for seconds at a time nothing arrives, and for half a minute when
        // the player's own reading stalls. That once counted as behind
        // ("under the target and arriving slower than one and a half times
        // the bitrate"): a film that was never short grew from 32 tunnels
        // to 200, and the peers it took on slowed its player's reads.
        let behind = player_buffer_s < read_ahead_target_s / 2.0;
        // Where the limit follows the pool, a new tunnel brings a place for
        // a peer: more help once nearly every tunnel carries one. While many
        // are empty, more would be as empty.
        // Where the limit is fixed, a stream gains nothing from more tunnels
        // while it holds all the peers it may, or while its tunnels already
        // have a place for every one of them: the new tunnels could take no
        // peer and the step would be judged useless.
        let empty = tunnels.iter().filter(|s| s.live_peers == 0).count();
        let room = if peers.follows {
            empty * 8 <= tunnels.len()
        } else {
            !peers.full && !peers.placed
        };
        let paused = self.growth_paused_until.is_some_and(|until| now < until);
        if self.startup_done && behind && room {
            let since = self.behind_since.get_or_insert(now);
            if !paused
                && now.duration_since(*since) >= Duration::from_secs(15)
                && self.growth.is_none()
                && (tunnels.len() as u32) < self.cfg.max
            {
                let count = (tunnels.len() as u32)
                    .max(1)
                    .min(self.cfg.max - tunnels.len() as u32);
                self.growth = Some((now, arrival_bps, ids));
                self.behind_since = Some(now);
                // It had shrunk and has to grow again: it was needed.
                if self.shrunk {
                    self.shrunk = false;
                    self.calm_needed = (self.calm_needed * 2).min(CALM_BEFORE_SHRINK * 32);
                }
                return vec![Action::Open(count)];
            }
        } else {
            self.behind_since = None;
        }
        // A pool that grew goes back to the size it started with once the
        // film has been calm (above) for a minute. The
        // tunnels a short film was given cost a calm one: on a TV the
        // player's own reads slowed down with the peers they brought. Those
        // without a peer go first, then those that bring least. (Not to
        // `min_active`, as it once did: a film that then needed more had
        // four tunnels and grew back fifteen seconds at a time.)
        if self.startup_done
            && self.growth.is_none()
            && let Some(since) = self.calm_since
        {
            let extra = tunnels.len().saturating_sub(self.cfg.start as usize);
            if extra > 0 && now.duration_since(since) >= self.calm_needed {
                self.calm_since = Some(now);
                self.shrunk = true;
                let mut by_use: Vec<&Sample> = tunnels.iter().collect();
                by_use.sort_by_key(|s| {
                    let holds = s.live_peers > 0 || s.known_peers > 0 || s.unanswered_peers > 0;
                    (holds, s.bytes_10s, std::cmp::Reverse(s.id))
                });
                let ids = by_use.iter().take(extra).map(|s| s.id).collect();
                return self.eject(ids, now, false);
            }
        }
        if tunnels.len() < (self.cfg.min_active as usize) {
            return vec![Action::Open(self.cfg.min_active - tunnels.len() as u32)];
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn cfg(start: u32, max: u32) -> PoolConfig {
        PoolConfig {
            start,
            min_active: 4,
            max,
        }
    }
    fn samples(n: u32, age: f32, bytes: u64) -> Vec<Sample> {
        (0..n)
            .map(|id| Sample {
                id,
                age_s: age,
                bytes_10s: bytes,
                live_peers: 1,
                known_peers: 0,
                unanswered_peers: 0,
            })
            .collect()
    }
    fn tick(
        pool: &mut Pool,
        base: Instant,
        t: u64,
        s: &[Sample],
        buf: f32,
        rate: u64,
        ready: bool,
    ) -> Vec<Action> {
        pool.tick(
            base + Duration::from_secs(t),
            s,
            buf,
            buf,
            30.,
            rate,
            ready,
            false,
            PeerRoom::default(),
        )
    }
    #[test]
    fn a_full_read_ahead_rates_nobody() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        // Every tunnel has delivered something; then one is given nothing,
        // because the read-ahead is full and the fastest take what there is.
        p.observe_totals(&(0..8).map(|id| (id, 1)).collect::<Vec<_>>());
        let mut s = samples(8, 40., 1000);
        s[0].bytes_10s = 0;
        for t in 1..60 {
            assert!(
                !tick(&mut p, b, t, &s, 30., 2_000_000, true)
                    .iter()
                    .any(|a| matches!(a, Action::Eject(_))),
                "a tunnel that was not asked was ejected at {t}"
            );
        }
    }
    #[test]
    fn behind_is_judged_from_the_players_buffer() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(4, 30., 100);
        // Two seconds are ready behind the read position, but the player
        // already holds forty: nothing is behind.
        for t in 1..40 {
            let at = b + Duration::from_secs(t);
            assert!(
                p.tick(
                    at,
                    &s,
                    2.,
                    40.,
                    30.,
                    1_000_000,
                    true,
                    false,
                    PeerRoom::default()
                )
                .is_empty()
            );
        }
    }
    #[test]
    fn opens_the_pool_and_defaults_to_32_on_every_device() {
        let mut p = Pool::new(cfg(8, 8));
        assert_eq!(
            tick(&mut p, Instant::now(), 0, &[], 0., 0, false),
            vec![Action::Open(8)]
        );
        let d = default_pool();
        assert_eq!((d.start, d.min_active, d.max), (32, 4, 256));
    }
    #[test]
    fn tunnels_without_a_peer_at_the_end_of_the_start_are_replaced_once() {
        for ready_time in [6, 15] {
            let b = Instant::now();
            let mut p = Pool::new(cfg(8, 8));
            tick(&mut p, b, 0, &[], 0., 0, false);
            let mut s = samples(8, 15., 1000);
            // Three brought nothing: one of them carries a peer that has
            // not delivered yet, two carry none.
            for t in &mut s[5..] {
                t.bytes_10s = 0;
            }
            (s[6].live_peers, s[7].live_peers) = (0, 0);
            // A tunnel with a connected peer stays: only the two without go.
            assert_eq!(
                tick(&mut p, b, ready_time, &s, 10., 2_000_000, ready_time == 6),
                vec![Action::Eject(vec![6, 7]), Action::Open(2)]
            );
            assert_eq!(p.ejected(), 2);
            assert!(
                !tick(&mut p, b, 16, &s, 10., 2_000_000, true)
                    .iter()
                    .any(|a| matches!(a, Action::Eject(_)))
            );
        }
    }
    #[test]
    fn a_tunnel_without_a_peer_is_replaced_after_three_ten_second_windows() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        // Every tunnel brought something during the start; then one loses
        // its peer and gets no other.
        let mut s = samples(8, 20., 1000);
        assert!(tick(&mut p, b, 1, &s, 15., 2_000_000, true).is_empty());
        (s[0].bytes_10s, s[0].live_peers) = (0, 0);
        for t in 2..30 {
            assert!(tick(&mut p, b, t, &s, 15., 2_000_000, true).is_empty());
        }
        assert_eq!(
            tick(&mut p, b, 30, &s, 15., 2_000_000, true),
            vec![Action::Eject(vec![0]), Action::Open(1)]
        );
    }
    #[test]
    fn a_tunnel_whose_peer_brings_nothing_for_three_windows_is_replaced() {
        // A peer answered through it and nothing has come since, while the
        // film wants more and the others deliver: the path is dead.
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut s = samples(8, 20., 1000);
        assert!(tick(&mut p, b, 1, &s, 15., 2_000_000, true).is_empty());
        s[0].bytes_10s = 0;
        for t in 2..30 {
            assert!(tick(&mut p, b, t, &s, 15., 2_000_000, true).is_empty());
        }
        assert_eq!(
            tick(&mut p, b, 30, &s, 15., 2_000_000, true),
            vec![Action::Eject(vec![0]), Action::Open(1)]
        );
    }
    #[test]
    fn a_slow_tunnel_that_carries_a_peer_is_kept() {
        // The owner's rule: a circuit with a connected peer stays. More
        // circuits are opened instead when the stream is short.
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut s = samples(8, 20., 1000);
        s[0].bytes_10s = 100;
        for t in 1..120 {
            let actions = tick(&mut p, b, t, &s, 15., 2_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
    }
    #[test]
    fn equal_slow_tunnels_are_not_rotated() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        for t in 1..300 {
            assert!(tick(&mut p, b, t, &samples(8, 30., 50), 15., 2_000_000, true).is_empty());
        }
    }
    #[test]
    fn at_most_a_quarter_of_the_tunnels_is_replaced_at_a_time() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        // After a start in which all delivered, four tunnels carry no peer
        // and four carry one.
        assert!(tick(&mut p, b, 1, &samples(8, 20., 1000), 15., 2_000_000, true).is_empty());
        let s: Vec<_> = (0..8)
            .map(|id| Sample {
                id,
                age_s: 20.,
                bytes_10s: if id < 4 { 0 } else { 1000 },
                live_peers: u32::from(id >= 4),
                known_peers: 0,
                unanswered_peers: 0,
            })
            .collect();
        for t in [10, 20] {
            assert!(tick(&mut p, b, t, &s, 15., 2_000_000, true).is_empty());
        }
        assert_eq!(
            tick(&mut p, b, 30, &s, 15., 2_000_000, true),
            vec![Action::Eject(vec![0, 1]), Action::Open(2)]
        );
    }
    #[test]
    fn silence_replaces_three_times_then_dies() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(8, 30., 0);
        for t in [15, 30, 60] {
            assert_eq!(
                tick(&mut p, b, t, &s, 0., 0, false),
                vec![Action::ReplaceAll]
            );
        }
        assert_eq!(tick(&mut p, b, 120, &s, 0., 0, false), vec![Action::Dead]);
    }
    #[test]
    fn a_byte_resets_silence_even_with_constant_rolling_rate() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(8, 20., 0);
        p.observe_totals(&[(0, 1)]);
        tick(&mut p, b, 10, &s, 0., 0, false);
        p.observe_totals(&[(0, 2)]);
        assert!(!tick(&mut p, b, 20, &s, 0., 0, false).contains(&Action::ReplaceAll));
        p.observe_totals(&[(0, 2)]);
        assert_eq!(
            tick(&mut p, b, 35, &s, 0., 0, false),
            vec![Action::ReplaceAll]
        );
    }
    #[test]
    fn a_full_read_ahead_keeps_every_tunnel_however_long_it_lasts() {
        // The pool used to close all but four after a minute of a full
        // read-ahead. When the film then needed more (a seek, a stretch of
        // higher bitrate, peers that left) it had four tunnels and eight
        // peers, grew back in steps of fifteen seconds, and stopped growing
        // for good after one step that did not help.
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(8, 30., 100);
        for t in 1..600 {
            let actions = tick(&mut p, b, t, &s, 30., 2_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        assert_eq!(p.ejected(), 0);
    }
    #[test]
    fn a_full_stream_does_not_grow_the_pool() {
        // Four tunnels, and the player behind for fifteen seconds: the pool
        // would double. While the stream holds all the peers it may, new
        // tunnels could take none, so it does not; nor is that a growth
        // that failed, which would stop growth for good.
        let b = Instant::now();
        let s = samples(4, 30., 100);
        let behind = |p: &mut Pool, t: u64, peers_full: bool| {
            p.tick(
                b + Duration::from_secs(t),
                &s,
                5.,
                5.,
                30.,
                1_000_000,
                true,
                false,
                PeerRoom {
                    full: peers_full,
                    placed: false,
                    follows: false,
                },
            )
        };
        let mut full = Pool::new(cfg(4, 16));
        tick(&mut full, b, 0, &[], 0., 0, false);
        assert!(behind(&mut full, 1, true).is_empty());
        assert!(behind(&mut full, 16, true).is_empty());
        // Room again: after fifteen seconds behind, it grows.
        assert!(behind(&mut full, 17, false).is_empty());
        assert_eq!(behind(&mut full, 32, false), vec![Action::Open(4)]);
        // The same without a full stream grows at once.
        let mut roomy = Pool::new(cfg(4, 16));
        tick(&mut roomy, b, 0, &[], 0., 0, false);
        assert!(behind(&mut roomy, 1, false).is_empty());
        assert_eq!(behind(&mut roomy, 16, false), vec![Action::Open(4)]);
    }
    #[test]
    fn a_step_that_does_not_help_keeps_what_carries_a_peer_and_pauses_growth_for_a_minute() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(4, 30., 100);
        tick(&mut p, b, 1, &s, 5., 1_000_000, true);
        assert_eq!(
            tick(&mut p, b, 16, &s, 5., 1_000_000, true),
            vec![Action::Open(4)]
        );
        // Of the four new tunnels two got a peer.
        let mut s = samples(8, 30., 100);
        for v in &mut s[4..] {
            v.age_s = 15.;
        }
        (s[6].live_peers, s[7].live_peers) = (0, 0);
        assert_eq!(
            tick(&mut p, b, 31, &s, 5., 1_050_000, true),
            vec![Action::Eject(vec![6, 7])],
            "only the new tunnels without a peer are closed"
        );
        // Still behind: nothing for a minute, then it grows again. (It once
        // stopped for the rest of the stream.)
        let s = samples(6, 60., 100);
        for t in 32..91 {
            let actions = tick(&mut p, b, t, &s, 5., 1_050_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        assert_eq!(
            tick(&mut p, b, 91, &s, 5., 1_050_000, true),
            vec![Action::Open(6)]
        );
    }
    #[test]
    fn a_stream_that_holds_its_read_ahead_and_waits_for_the_player_does_not_grow() {
        // Seen on a TV, 2026-12-07: a 26 GiB film, 31 s of read-ahead, 28 s
        // of it held, the stream calm. A full cache asks for nothing until
        // the player has taken some, so for seconds at a time nothing
        // arrives. That counted as behind ("under the target and arriving
        // slower than one and a half times the bitrate"): the pool grew
        // from 32 tunnels to 200 on a film that was never short, and the
        // peers it took on slowed the reads of its own player.
        let follows = PeerRoom {
            full: false,
            placed: false,
            follows: true,
        };
        let b = Instant::now();
        let mut p = Pool::new(cfg(32, 256));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(32, 60., 1000);
        for t in 1..180 {
            // A burst refills the cache now and then; in between, and for
            // half a minute while the player's own reading stalls, nothing
            // arrives.
            let arrival = if t % 40 < 34 { 0 } else { 80_000_000 };
            let actions = p.tick(
                b + Duration::from_secs(t),
                &s,
                28.,
                30.,
                31.,
                arrival,
                true,
                false,
                follows,
            );
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        // Short of film (a third of the read-ahead in hand) it does grow.
        let mut opened = Vec::new();
        for t in 180..220 {
            opened.extend(p.tick(
                b + Duration::from_secs(t),
                &s,
                8.,
                10.,
                31.,
                2_000_000,
                true,
                false,
                follows,
            ));
        }
        assert_eq!(opened, vec![Action::Open(32)]);
    }
    /// A pool of four that grew to eight in a step that helped, at the
    /// second after its judgement. Of the newcomers one holds no peer and
    /// the others deliver less than the four it started with.
    fn grown() -> (Pool, Instant, Vec<Sample>, u64) {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let four = samples(4, 30., 1000);
        tick(&mut p, b, 1, &four, 5., 1_000_000, true);
        assert_eq!(
            tick(&mut p, b, 16, &four, 5., 1_000_000, true),
            vec![Action::Open(4)]
        );
        let mut eight = samples(8, 30., 1000);
        (eight[4].bytes_10s, eight[6].bytes_10s, eight[7].bytes_10s) = (500, 800, 200);
        (eight[5].bytes_10s, eight[5].live_peers) = (0, 0);
        // The step is judged, and it helped; the film now holds 29 of its
        // 30 seconds of read-ahead.
        assert!(tick(&mut p, b, 31, &eight, 29., 2_000_000, true).is_empty());
        (p, b, eight, 31)
    }
    #[test]
    fn a_pool_that_grew_goes_back_to_its_start_after_a_minute_of_holding_its_read_ahead() {
        // The owner's word, 2026-12-07, after a film whose reads slowed
        // down with the peers a grown pool had taken on: back to the size
        // it started with, not to the four it once shrank to.
        let (mut p, b, eight, at) = grown();
        // The film holds 29 of its 30 seconds of read-ahead.
        for t in at + 1..at + 60 {
            let actions = tick(&mut p, b, t, &eight, 29., 1_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        // The one without a peer goes first, then those that bring least;
        // the four it started with stay.
        assert_eq!(
            tick(&mut p, b, at + 60, &eight, 29., 1_000_000, true),
            vec![Action::Eject(vec![5, 7, 4, 6])]
        );
        let four = samples(4, 120., 1000);
        for t in at + 61..at + 300 {
            let actions = tick(&mut p, b, t, &four, 29., 1_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
    }
    #[test]
    fn a_dip_of_a_few_seconds_under_nine_tenths_does_not_restart_the_minute() {
        // What is counted is the film held without a gap, and with big
        // pieces the newest one at the far end is seconds of it: a piece of
        // 16 MiB is more than four seconds of a 30 Mbit/s film. A minute
        // without one such tick would seldom come on the very films the
        // shrinking is for.
        let (mut p, b, mut eight, at) = grown();
        // (All eight carry a peer here: with the film a little under full
        // the one without would be replaced as idle, which is another
        // rule's business.)
        (eight[5].bytes_10s, eight[5].live_peers) = (100, 1);
        for t in at + 1..at + 60 {
            // Four seconds out of every ten the film holds 25 of 30.
            let held = if t % 10 < 4 { 25. } else { 29. };
            let actions = tick(&mut p, b, t, &eight, held, 1_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        assert_eq!(
            tick(&mut p, b, at + 60, &eight, 29., 1_000_000, true).len(),
            1
        );
    }
    #[test]
    fn five_seconds_under_nine_tenths_or_one_short_of_film_restart_the_minute() {
        let (mut p, b, eight, at) = grown();
        for t in at + 1..at + 50 {
            assert!(tick(&mut p, b, t, &eight, 29., 1_000_000, true).is_empty());
        }
        // Five ticks in a row at 20 of 30 seconds: not short, and not calm.
        for t in at + 50..at + 55 {
            assert!(tick(&mut p, b, t, &eight, 20., 1_000_000, true).is_empty());
        }
        for t in at + 55..at + 115 {
            let actions = tick(&mut p, b, t, &eight, 29., 1_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        assert_eq!(
            tick(&mut p, b, at + 115, &eight, 29., 1_000_000, true).len(),
            1
        );
    }
    #[test]
    fn a_pool_that_had_to_grow_again_waits_twice_as_long_before_it_shrinks_again() {
        // A film that needs more than the pool it started with: grown, calm
        // for a minute, shrunk, short again, grown again... for as long as
        // it played, with the buffer down to a few seconds in every round.
        // Each time it has to grow again after shrinking, the calm it must
        // show before the next shrinking doubles.
        let (mut p, b, eight, at) = grown();
        let four = samples(4, 300., 1000);
        let mut t = at;
        let mut shrunk_after = Vec::new();
        for _round in 0..3 {
            // Calm until it shrinks.
            let calm_from = t;
            loop {
                t += 1;
                let actions = tick(&mut p, b, t, &eight, 29., 1_000_000, true);
                if !actions.is_empty() {
                    assert!(matches!(actions[..], [Action::Eject(_)]), "{actions:?}");
                    shrunk_after.push(t - calm_from);
                    break;
                }
                assert!(t - calm_from < 2000, "never shrank");
            }
            // Short of film until it grows again, and the step helps.
            loop {
                t += 1;
                let actions = tick(&mut p, b, t, &four, 5., 1_000_000, true);
                if actions == vec![Action::Open(4)] {
                    break;
                }
                assert!(actions.is_empty(), "{actions:?} at {t}");
            }
            t += 15;
            assert!(tick(&mut p, b, t, &eight, 29., 2_000_000, true).is_empty());
        }
        assert_eq!(shrunk_after, [60, 120, 240]);
    }
    #[test]
    fn the_pool_does_not_grow_before_the_start_is_over_and_counts_from_there() {
        // A stream that is not ready after fifteen seconds was behind all
        // that time. Grown in the tick its start ended, the step was judged
        // before the peers let go at that moment were back, failed, and cost
        // 32 tunnels closed and a minute's pause right at the start.
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(4, 30., 100);
        for t in 1..15 {
            assert!(tick(&mut p, b, t, &s, 5., 1_000_000, false).is_empty());
        }
        // The start ends at fifteen seconds; nothing is opened until the
        // player has been behind for fifteen more.
        for t in 15..30 {
            let actions = tick(&mut p, b, t, &s, 5., 1_000_000, false);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        assert_eq!(
            tick(&mut p, b, 30, &s, 5., 1_000_000, false),
            vec![Action::Open(4)]
        );
    }
    #[test]
    fn a_step_that_fails_closes_no_tunnel_a_peer_is_on_its_way_to() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(4, 30., 100);
        tick(&mut p, b, 1, &s, 5., 1_000_000, true);
        assert_eq!(
            tick(&mut p, b, 16, &s, 5., 1_000_000, true),
            vec![Action::Open(4)]
        );
        // Of the four new tunnels: one holds a place for a peer that is
        // being dialled again, one has a connection that has not answered
        // yet, two have nothing.
        let mut s = samples(8, 30., 100);
        for v in &mut s[4..] {
            (v.age_s, v.live_peers) = (15., 0);
        }
        s[4].known_peers = 1;
        s[5].unanswered_peers = 1;
        assert_eq!(
            tick(&mut p, b, 31, &s, 5., 1_050_000, true),
            vec![Action::Eject(vec![6, 7])]
        );
    }
    #[test]
    fn steps_that_keep_failing_are_tried_ever_more_rarely() {
        // A device that is itself the limit gains nothing from more tunnels,
        // and a swarm with nobody left gives new ones nobody: the pause
        // doubles with every step in a row that did not help.
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 1024));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut n = 4u32;
        let mut s = samples(n, 30., 100);
        tick(&mut p, b, 1, &s, 5., 1_000_000, true);
        let mut opened_at = Vec::new();
        for t in 2..1000 {
            for a in tick(&mut p, b, t, &s, 5., 1_000_000, true) {
                if let Action::Open(more) = a {
                    opened_at.push(t);
                    n += more;
                    s = samples(n, 30., 100);
                }
            }
        }
        // Steps at 16 s, then after pauses of 60, 120, 240 and 480 seconds
        // (each counted from the judgement fifteen seconds after its step).
        assert_eq!(opened_at, [16, 91, 226, 481, 976], "{opened_at:?}");
    }
    #[test]
    fn a_tunnel_that_holds_a_place_for_a_peer_being_dialled_again_is_not_replaced() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut s = samples(8, 20., 1000);
        assert!(tick(&mut p, b, 1, &s, 15., 2_000_000, true).is_empty());
        (s[0].bytes_10s, s[0].live_peers, s[0].known_peers) = (0, 0, 1);
        for t in 2..60 {
            let actions = tick(&mut p, b, t, &s, 15., 2_000_000, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
    }
    #[test]
    fn replacing_tunnels_pauses_after_four_that_did_not_help_and_starts_again() {
        // It once stopped for the rest of the stream: a path that went dead
        // afterwards was never replaced.
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut weak_id = 0;
        let mut next = 8;
        let mut born = 0;
        let mut replaced_at = Vec::new();
        for t in 1..700 {
            let mut current: Vec<_> = (1..8)
                .map(|id| Sample {
                    id,
                    age_s: t as f32,
                    bytes_10s: 1000,
                    live_peers: 1,
                    known_peers: 0,
                    unanswered_peers: 0,
                })
                .collect();
            current.push(Sample {
                id: weak_id,
                age_s: (t - born) as f32,
                bytes_10s: 0,
                live_peers: 0,
                known_peers: 0,
                unanswered_peers: 0,
            });
            for action in tick(&mut p, b, t, &current, 15., 2_000_000, true) {
                if let Action::Eject(_) = action {
                    replaced_at.push(t);
                    weak_id = next;
                    next += 1;
                    born = t;
                }
            }
        }
        assert!(
            replaced_at.len() > 4,
            "replacing began again: {replaced_at:?}"
        );
        let gap = replaced_at[4] - replaced_at[3];
        assert!(gap >= 300, "after a pause of five minutes: {replaced_at:?}");
    }
    #[test]
    fn a_pool_whose_limit_follows_it_grows_when_its_tunnels_carry_peers_and_the_film_is_short() {
        // One peer to a tunnel, and as many peers as tunnels: every tunnel
        // carrying its peer is a stream that holds all it may. That is when
        // more tunnels help, each bringing a place for one more peer.
        let follows = PeerRoom {
            full: true,
            placed: true,
            follows: true,
        };
        let step = |p: &mut Pool, b: Instant, t: u64, s: &[Sample]| {
            p.tick(
                b + Duration::from_secs(t),
                s,
                5.,
                5.,
                30.,
                1_000_000,
                true,
                false,
                follows,
            )
        };
        let b = Instant::now();
        let mut p = Pool::new(cfg(32, 256));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(32, 30., 1000);
        assert!(step(&mut p, b, 1, &s).is_empty());
        assert_eq!(
            step(&mut p, b, 16, &s),
            vec![Action::Open(32)],
            "32 become 64"
        );
        // With many of them empty, more tunnels would be as empty.
        let mut p = Pool::new(cfg(32, 256));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut s = samples(32, 30., 1000);
        assert!(step(&mut p, b, 1, &s).is_empty());
        for v in &mut s[..5] {
            (v.bytes_10s, v.live_peers) = (0, 0);
        }
        for t in 2..29 {
            let actions = step(&mut p, b, t, &s);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        // Never past the most it may have.
        let mut p = Pool::new(cfg(32, 40));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(32, 30., 1000);
        step(&mut p, b, 1, &s);
        assert_eq!(step(&mut p, b, 16, &s), vec![Action::Open(8)]);
    }
    #[test]
    fn productive_growth_can_double_again_to_max() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        tick(&mut p, b, 1, &samples(4, 30., 100), 5., 1_000_000, true);
        assert_eq!(
            tick(&mut p, b, 16, &samples(4, 30., 100), 5., 1_000_000, true),
            vec![Action::Open(4)]
        );
        assert_eq!(
            tick(&mut p, b, 31, &samples(8, 30., 100), 5., 2_000_000, true),
            vec![Action::Open(8)]
        );
        assert!(tick(&mut p, b, 46, &samples(16, 30., 100), 5., 4_000_000, true).is_empty());
    }
    #[test]
    fn shortfall_is_repaired() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        assert_eq!(
            tick(&mut p, b, 1, &samples(3, 30., 100), 15., 2_000_000, false),
            vec![Action::Open(1)]
        );
    }
    #[test]
    fn idle_tunnels_of_a_full_buffer_are_neither_closed_nor_replaced() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        tick(&mut p, b, 1, &samples(8, 1., 100), 30., 0, true);
        for t in 2..180 {
            let actions = tick(&mut p, b, t, &samples(8, t as f32, 0), 30., 0, true);
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
    }
    #[test]
    fn replacements_stop_after_four_unhelpful_outcomes() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut weak_id = 0;
        let mut next = 8;
        let mut born = 0;
        for t in 1..260 {
            let mut current: Vec<_> = (1..8)
                .map(|id| Sample {
                    id,
                    age_s: t as f32,
                    bytes_10s: 1000,
                    live_peers: 1,
                    known_peers: 0,
                    unanswered_peers: 0,
                })
                .collect();
            // One tunnel never gets a peer, and neither does any that
            // takes its place.
            current.push(Sample {
                id: weak_id,
                age_s: (t - born) as f32,
                bytes_10s: 0,
                live_peers: 0,
                known_peers: 0,
                unanswered_peers: 0,
            });
            for action in tick(&mut p, b, t, &current, 15., 2_000_000, true) {
                if let Action::Eject(ids) = action {
                    assert_eq!(ids, vec![weak_id]);
                    weak_id = next;
                    next += 1;
                    born = t;
                }
            }
        }
        assert_eq!(p.ejected(), 4, "useless replacements must stop");
    }
    /// A pool driven a second at a time, its actions applied as the engine
    /// applies them.
    struct Sim {
        pool: Pool,
        base: Instant,
        t: u64,
        tunnels: Vec<Sample>,
        next: u32,
    }
    impl Sim {
        fn new(start: u32) -> Sim {
            Sim::growing(start, start)
        }
        /// A pool that starts with `start` tunnels and may grow to `max`.
        fn growing(start: u32, max: u32) -> Sim {
            let base = Instant::now();
            let mut pool = Pool::new(cfg(start, max));
            assert_eq!(
                tick(&mut pool, base, 0, &[], 0., 0, false),
                vec![Action::Open(start)]
            );
            Sim {
                pool,
                base,
                t: 0,
                tunnels: samples(start, 0., 100),
                next: start,
            }
        }
        /// One second. A tunnel opened now delivers `new_bytes` in its ten
        /// seconds, and holds a peer if that is more than nothing.
        fn step(
            &mut self,
            buffered: f32,
            arrival: u64,
            peers: PeerRoom,
            new_bytes: u64,
        ) -> Vec<Action> {
            self.t += 1;
            for s in &mut self.tunnels {
                s.age_s += 1.0;
            }
            let actions = self.pool.tick(
                self.base + Duration::from_secs(self.t),
                &self.tunnels,
                buffered,
                buffered,
                30.,
                arrival,
                true,
                false,
                peers,
            );
            for a in &actions {
                match a {
                    Action::Open(n) => {
                        for _ in 0..*n {
                            self.tunnels.push(Sample {
                                id: self.next,
                                age_s: 0.,
                                bytes_10s: new_bytes,
                                live_peers: u32::from(new_bytes > 0),
                                known_peers: 0,
                                unanswered_peers: 0,
                            });
                            self.next += 1;
                        }
                    }
                    Action::Eject(ids) => self.tunnels.retain(|s| !ids.contains(&s.id)),
                    _ => {}
                }
            }
            actions
        }
    }

    #[test]
    fn a_stream_one_peer_short_does_not_grow_into_nothing() {
        // A pool that starts with four tunnels and a film they cannot feed.
        // It grows while the player is behind: eight tunnels, then sixteen,
        // which at two peers each have a place for all 32. One of the 32 is
        // still being dialled, so the stream is not full; but sixteen more
        // tunnels would add no place. Opening them would be judged useless
        // fifteen seconds later and stop growth for the rest of the stream.
        let all_placed = PeerRoom {
            full: false,
            placed: true,
            follows: false,
        };
        let mut sim = Sim::growing(4, 32);
        // Behind: each doubling doubles what arrives, up to sixteen tunnels.
        for _ in 0..120 {
            let (arrival, peers) = match sim.tunnels.len() {
                4 => (1_000_000, PeerRoom::default()),
                8 => (2_000_000, PeerRoom::default()),
                _ => (4_000_000, all_placed),
            };
            let actions = sim.step(5., arrival, peers, 100);
            assert!(
                sim.tunnels.len() <= 16,
                "grew past sixteen tunnels at {} s: {actions:?}",
                sim.t
            );
        }
        assert_eq!(sim.tunnels.len(), 16);
        // Behind still, and now with room for more peers: it must grow.
        let mut grew = false;
        for _ in 0..60 {
            let actions = sim.step(5., 4_000_000, PeerRoom::default(), 100);
            grew |= actions.iter().any(|a| matches!(a, Action::Open(_)));
        }
        assert!(grew, "growth had been stopped for good");
    }

    #[test]
    fn peerless_tunnels_of_a_full_stream_are_not_rated() {
        // 32 peers on twenty tunnels, as they came before the stream was
        // ready, and twelve tunnels that hold none and can take none: the
        // stream is full. Their silence says nothing about their circuits.
        // Replaced as weak, their replacements would do no better, and after
        // four of those the pool stops replacing weak tunnels altogether.
        let full = PeerRoom {
            full: true,
            placed: true,
            follows: false,
        };
        let mut sim = Sim::new(32);
        sim.step(15., 2_000_000, full, 0);
        for s in &mut sim.tunnels {
            if s.id < 12 {
                (s.bytes_10s, s.live_peers) = (0, 0);
            } else {
                s.bytes_10s = 1000;
            }
        }
        for _ in 0..200 {
            sim.step(15., 2_000_000, full, 0);
        }
        assert_eq!(
            sim.pool.ejected(),
            0,
            "tunnels that could take no peer were replaced"
        );
        // A tunnel with a peer turns slow, a hundredth of the others: it
        // carries a connected peer, and stays.
        let slow = 12;
        sim.tunnels
            .iter_mut()
            .find(|s| s.id == slow)
            .unwrap()
            .bytes_10s = 10;
        for _ in 0..120 {
            sim.step(15., 2_000_000, full, 0);
        }
        assert_eq!(sim.pool.ejected(), 0, "a tunnel with a peer was closed");
    }
}
