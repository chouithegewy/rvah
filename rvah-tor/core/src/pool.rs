//! Relative tunnel rating and pool sizing, with no networking or wall-clock reads.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
#[derive(Debug, Clone, Copy)]
pub struct PoolConfig {
    pub start: u32,
    pub min_active: u32,
    pub max: u32,
}
/// 32 tunnels on every device. On a four-core TV (with the faster relay
/// crypto), 32 delivered a fifth more than 8 and cost no more CPU per MiB:
/// docs/measurements/2026-11-shield-circuits.md.
pub fn default_pool() -> PoolConfig {
    let n = 32;
    PoolConfig {
        start: n,
        min_active: 4,
        max: n,
    }
}
#[derive(Debug, Clone)]
pub struct Sample {
    pub id: u32,
    pub age_s: f32,
    pub bytes_10s: u64,
    /// Live peers on the tunnel.
    pub live_peers: u32,
}
/// What the stream's limit of live peers leaves the pool to do. Both are
/// false until the limit applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerRoom {
    /// The stream holds all the live peers it may: a tunnel without a peer
    /// can get none.
    pub full: bool,
    /// The tunnels already have a place for every peer the stream may hold:
    /// more tunnels would add none.
    pub placed: bool,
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
    rotation_stopped: bool,
    ejected: u32,
    full_since: Option<Instant>,
    behind_since: Option<Instant>,
    growth: Option<(Instant, u64, HashSet<u32>)>,
    growth_stopped: bool,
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
            rotation_stopped: false,
            ejected: 0,
            full_since: None,
            behind_since: None,
            growth: None,
            growth_stopped: false,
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
        bitrate_bps: u64,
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
            let zeros = tunnels
                .iter()
                .filter(|s| !self.rated[&s.id].seen_data)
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
                self.rotation_stopped =
                    self.outcomes.len() == 4 && self.outcomes.iter().all(|v| *v);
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
            if r.weak >= 3
                && Some(s.id) != best
                && now.duration_since(r.refilled) >= Duration::from_secs(20)
            {
                weak.push((s.bytes_10s, s.id));
            }
        }
        if self.startup_done && !self.rotation_stopped && !weak.is_empty() {
            weak.sort_unstable();
            weak.truncate((tunnels.len() / 4).max(1));
            return self.eject(weak.into_iter().map(|(_, id)| id).collect(), now, true);
        }
        if buffered_s >= read_ahead_target_s {
            let since = self.full_since.get_or_insert(now);
            // Tunnels playback does not need stay while they have work to
            // do for the cache.
            if now.duration_since(*since) >= Duration::from_secs(60)
                && tunnels.len() > self.cfg.min_active as usize
                && !spare_work
            {
                let mut sorted = tunnels.to_vec();
                sorted.sort_by_key(|s| s.bytes_10s);
                let ids = sorted
                    .iter()
                    .take(tunnels.len() - self.cfg.min_active as usize)
                    .map(|s| s.id)
                    .collect();
                self.behind_since = None;
                return self.eject(ids, now, false);
            }
        } else {
            self.full_since = None;
        }
        if let Some((since, baseline, old)) = &self.growth
            && now.duration_since(*since) >= Duration::from_secs(15)
        {
            let failed = (*baseline == 0 && arrival_bps == 0)
                || u128::from(arrival_bps) * 10 < u128::from(*baseline) * 11;
            let old = old.clone();
            self.growth = None;
            if failed {
                self.growth_stopped = true;
                let mut newest: Vec<_> = tunnels.iter().filter(|s| !old.contains(&s.id)).collect();
                newest.sort_by(|a, b| a.age_s.total_cmp(&b.age_s));
                let n = (tunnels.len() / 2)
                    .min(tunnels.len().saturating_sub(self.cfg.min_active as usize));
                let ids = newest.into_iter().take(n).map(|s| s.id).collect();
                return self.eject(ids, now, false);
            }
        }
        // Behind is judged with what the player already holds: one that is
        // filling its own buffer is not about to run dry.
        let behind = player_buffer_s < read_ahead_target_s / 2.0
            || (player_buffer_s < read_ahead_target_s
                && u128::from(arrival_bps) * 2 < u128::from(bitrate_bps) * 3);
        // A stream gains nothing from more tunnels while it holds all the
        // peers it may, or while its tunnels already have a place for every
        // one of them: the new tunnels could take no peer, the step would be
        // judged useless, and growth would stop for the rest of the stream.
        if behind && !self.growth_stopped && !peers.full && !peers.placed {
            let since = self.behind_since.get_or_insert(now);
            if now.duration_since(*since) >= Duration::from_secs(15)
                && self.growth.is_none()
                && (tunnels.len() as u32) < self.cfg.max
            {
                let count = (tunnels.len() as u32)
                    .max(1)
                    .min(self.cfg.max - tunnels.len() as u32);
                self.growth = Some((now, arrival_bps, ids));
                self.behind_since = Some(now);
                return vec![Action::Open(count)];
            }
        } else {
            self.behind_since = None;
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
            1_000_000,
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
        assert_eq!((d.start, d.min_active, d.max), (32, 4, 32));
    }
    #[test]
    fn startup_zeros_are_ejected_once_at_ready_or_fifteen_seconds() {
        for ready_time in [6, 15] {
            let b = Instant::now();
            let mut p = Pool::new(cfg(8, 8));
            tick(&mut p, b, 0, &[], 0., 0, false);
            let mut s = samples(8, 15., 1000);
            for t in &mut s[5..] {
                t.bytes_10s = 0;
            }
            assert_eq!(
                tick(&mut p, b, ready_time, &s, 10., 2_000_000, ready_time == 6),
                vec![Action::Eject(vec![5, 6, 7]), Action::Open(3)]
            );
            assert_eq!(p.ejected(), 3);
            assert!(
                !tick(&mut p, b, 16, &s, 10., 2_000_000, true)
                    .iter()
                    .any(|a| matches!(a, Action::Eject(_)))
            );
        }
    }
    #[test]
    fn weak_requires_three_distinct_ten_second_windows() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let mut s = samples(8, 20., 1000);
        s[0].bytes_10s = 100;
        for t in 1..30 {
            assert!(tick(&mut p, b, t, &s, 15., 2_000_000, true).is_empty());
        }
        assert_eq!(
            tick(&mut p, b, 30, &s, 15., 2_000_000, true),
            vec![Action::Eject(vec![0]), Action::Open(1)]
        );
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
    fn never_best_and_at_most_a_quarter() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s: Vec<_> = (0..8)
            .map(|id| Sample {
                id,
                age_s: 20.,
                bytes_10s: 4u64.pow(id),
                live_peers: 1,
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
    fn full_for_sixty_seconds_shrinks_to_four() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(8, 30., 100);
        assert!(tick(&mut p, b, 1, &s, 30., 2_000_000, true).is_empty());
        assert!(tick(&mut p, b, 60, &s, 30., 2_000_000, true).is_empty());
        assert_eq!(
            tick(&mut p, b, 61, &s, 30., 2_000_000, true),
            vec![Action::Eject(vec![0, 1, 2, 3])]
        );
    }
    #[test]
    fn spare_work_keeps_the_pool_from_shrinking() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(8, 30., 100);
        // The read-ahead is full, but the tunnels are fetching for the cache.
        for t in 1..200 {
            let at = b + Duration::from_secs(t);
            let actions = p.tick(
                at,
                &s,
                30.,
                30.,
                30.,
                2_000_000,
                1_000_000,
                true,
                true,
                PeerRoom::default(),
            );
            assert!(actions.is_empty(), "{actions:?} at {t}");
        }
        // Without it they would have been closed after a minute.
        assert_eq!(
            p.tick(
                b + Duration::from_secs(261),
                &s,
                30.,
                30.,
                30.,
                2_000_000,
                1_000_000,
                true,
                false,
                PeerRoom::default()
            ),
            vec![Action::Eject(vec![0, 1, 2, 3])]
        );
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
                1_000_000,
                true,
                false,
                PeerRoom {
                    full: peers_full,
                    placed: false,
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
    fn doubles_and_undoes_unhelpful_growth() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(4, 16));
        tick(&mut p, b, 0, &[], 0., 0, false);
        let s = samples(4, 30., 100);
        tick(&mut p, b, 1, &s, 5., 1_000_000, true);
        assert_eq!(
            tick(&mut p, b, 16, &s, 5., 1_000_000, true),
            vec![Action::Open(4)]
        );
        let mut s = samples(8, 30., 100);
        for v in &mut s[4..] {
            v.age_s = 15.;
        }
        assert_eq!(
            tick(&mut p, b, 31, &s, 5., 1_050_000, true),
            vec![Action::Eject(vec![4, 5, 6, 7])]
        );
        assert!(tick(&mut p, b, 60, &samples(4, 30., 100), 5., 1_000_000, true).is_empty());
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
    fn a_full_buffer_never_regrows_idle_tunnels() {
        let b = Instant::now();
        let mut p = Pool::new(cfg(8, 8));
        tick(&mut p, b, 0, &[], 0., 0, false);
        tick(&mut p, b, 1, &samples(8, 1., 100), 30., 0, true);
        assert_eq!(
            tick(&mut p, b, 61, &samples(8, 61., 0), 30., 0, true),
            vec![Action::Eject(vec![0, 1, 2, 3])]
        );
        let remaining: Vec<_> = samples(8, 100., 0).into_iter().skip(4).collect();
        for t in 62..180 {
            assert!(
                tick(&mut p, b, t, &remaining, 30., 0, true).is_empty(),
                "idle full buffer reopened tunnels at {t}"
            );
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
                })
                .collect();
            current.push(Sample {
                id: weak_id,
                age_s: (t - born) as f32,
                bytes_10s: 100,
                live_peers: 1,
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
            let base = Instant::now();
            let mut pool = Pool::new(cfg(start, start));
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
                1_000_000,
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
        // A film that four tunnels cannot feed. The pool shrinks to four
        // after a minute of full read-ahead and grows back while the player
        // is behind: eight tunnels, then sixteen, which at two peers each
        // have a place for all 32. One of the 32 is still being dialled, so
        // the stream is not full; but sixteen more tunnels would add no
        // place. Opening them would be judged useless fifteen seconds later
        // and stop growth for the rest of the stream.
        let all_placed = PeerRoom {
            full: false,
            placed: true,
        };
        let full = PeerRoom {
            full: true,
            placed: true,
        };
        let mut sim = Sim::new(32);
        while sim.tunnels.len() > 4 {
            sim.step(30., 4_000_000, full, 100);
            assert!(sim.t < 100);
        }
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
        // The read-ahead fills and stays full for a minute: four again.
        while sim.tunnels.len() > 4 {
            sim.step(30., 4_000_000, full, 100);
            assert!(sim.t < 400);
        }
        // Behind again, with room for 24 more peers: it must still grow.
        let mut grew = false;
        for _ in 0..60 {
            let actions = sim.step(5., 1_000_000, PeerRoom::default(), 100);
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
        // A tunnel with a peer turns weak, a hundredth of the others: it is
        // still replaced.
        let weak = 12;
        sim.tunnels
            .iter_mut()
            .find(|s| s.id == weak)
            .unwrap()
            .bytes_10s = 10;
        let mut replaced = false;
        for _ in 0..120 {
            for a in sim.step(15., 2_000_000, full, 0) {
                if let Action::Eject(ids) = a {
                    replaced |= ids.contains(&weak);
                }
            }
        }
        assert!(replaced, "a weak tunnel with a peer was not replaced");
    }
}
