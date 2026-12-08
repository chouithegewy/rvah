//! What the engine did about its peers, counted for a stream's status:
//! answers turned away and dialled again, peers let go, failed piece
//! checks, strikes, bans and circuits replaced for bad blocks.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A snapshot of a torrent's [`PeerPolicyCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerPolicyStats {
    /// Answers closed because their tunnel, or the stream, already held all
    /// the peers it may.
    pub answers_turned_away: u64,
    /// Addresses known to answer that were dialled again.
    pub answers_dialled_again: u64,
    /// Peers let go to bring the stream down to its limit.
    pub peers_let_go: u64,
    /// Peers that shared a tunnel and were let go to be dialled again
    /// through a tunnel that carried none.
    pub peers_moved: u64,
    /// Pieces whose check failed.
    pub failed_checks: u64,
    /// Strikes given to the senders of bad blocks.
    pub peers_struck: u64,
    /// Peers banned for a second strike through another circuit.
    pub peers_banned: u64,
    /// Circuits removed because a bad block came through them.
    pub circuits_replaced: u64,
}

/// The counters behind [`PeerPolicyStats`]. Each is added to by the task
/// that does what it counts.
#[derive(Debug, Default)]
pub(crate) struct PeerPolicyCounters {
    answers_turned_away: AtomicU64,
    answers_dialled_again: AtomicU64,
    peers_let_go: AtomicU64,
    peers_moved: AtomicU64,
    failed_checks: AtomicU64,
    peers_struck: AtomicU64,
    peers_banned: AtomicU64,
    circuits_replaced: AtomicU64,
}

impl PeerPolicyCounters {
    pub fn add_answers_turned_away(&self) {
        self.answers_turned_away.fetch_add(1, Relaxed);
    }
    pub fn add_answers_dialled_again(&self) {
        self.answers_dialled_again.fetch_add(1, Relaxed);
    }
    pub fn add_peers_let_go(&self) {
        self.peers_let_go.fetch_add(1, Relaxed);
    }
    pub fn add_peers_moved(&self) {
        self.peers_moved.fetch_add(1, Relaxed);
    }
    pub fn add_failed_checks(&self) {
        self.failed_checks.fetch_add(1, Relaxed);
    }
    pub fn add_peers_struck(&self) {
        self.peers_struck.fetch_add(1, Relaxed);
    }
    pub fn add_peers_banned(&self) {
        self.peers_banned.fetch_add(1, Relaxed);
    }
    pub fn add_circuits_replaced(&self) {
        self.circuits_replaced.fetch_add(1, Relaxed);
    }
    pub fn snapshot(&self) -> PeerPolicyStats {
        PeerPolicyStats {
            answers_turned_away: self.answers_turned_away.load(Relaxed),
            answers_dialled_again: self.answers_dialled_again.load(Relaxed),
            peers_let_go: self.peers_let_go.load(Relaxed),
            peers_moved: self.peers_moved.load(Relaxed),
            failed_checks: self.failed_checks.load(Relaxed),
            peers_struck: self.peers_struck.load(Relaxed),
            peers_banned: self.peers_banned.load(Relaxed),
            circuits_replaced: self.circuits_replaced.load(Relaxed),
        }
    }
}
