pub mod initializing;
pub mod live;
pub mod paused;
pub mod stats;
mod streaming;
pub mod utils;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Context;
use anyhow::bail;
use arc_swap::ArcSwapOption;
use buffers::ByteBufOwned;
use bytes::Bytes;
use futures::FutureExt;
use futures::future::BoxFuture;
use librqbit_core::hash_id::Id20;
use librqbit_core::lengths::{Lengths, ValidPieceIndex};

use librqbit_core::spawn_utils::spawn_with_cancel;
use librqbit_core::torrent_metainfo::ValidatedTorrentMetaV1Info;
pub use live::*;
use parking_lot::RwLock;

use tokio::sync::Notify;
use tokio::time::timeout;
use tokio_stream::StreamExt;
use tokio_util::sync::CancellationToken;
use tracing::debug;
use tracing::debug_span;
use tracing::trace;
use tracing::warn;

use crate::Session;
use crate::chunk_tracker::ChunkTracker;
use crate::file_info::FileInfo;
use crate::limits::LimitsConfig;
use crate::session::TorrentId;
use crate::spawn_utils::BlockingSpawner;
use crate::storage::BoxStorageFactory;
use crate::storage::TorrentStorage;
use crate::stream_connect::StreamConnector;
use crate::torrent_state::stats::LiveStats;
use crate::type_aliases::FileInfos;
use crate::type_aliases::PeerStream;

use initializing::TorrentStateInitializing;

use self::paused::TorrentStatePaused;
pub use self::stats::{TorrentStats, TorrentStatsState};
pub use self::streaming::FileStream;

// State machine transitions.
//
// - error -> initializing
// - initializing -> paused
// - paused -> live
// - live -> paused
//
// - initializing -> error
// - live -> error
pub enum ManagedTorrentState {
    Initializing(Arc<TorrentStateInitializing>),
    Paused(TorrentStatePaused),
    Live(Arc<TorrentStateLive>),
    Error(anyhow::Error),

    // This is used when swapping between states, outside world should never see it.
    None,
}

impl ManagedTorrentState {
    pub fn name(&self) -> &'static str {
        match self {
            ManagedTorrentState::Initializing(_) => "initializing",
            ManagedTorrentState::Paused(_) => "paused",
            ManagedTorrentState::Live(_) => "live",
            ManagedTorrentState::Error(_) => "error",
            ManagedTorrentState::None => "<invalid: none>",
        }
    }

    fn assert_paused(self) -> TorrentStatePaused {
        match self {
            Self::Paused(paused) => paused,
            _ => panic!("Expected paused state"),
        }
    }

    pub(crate) fn take(&mut self) -> Self {
        std::mem::replace(self, Self::None)
    }
}

pub(crate) struct ManagedTorrentLocked {
    // The torrent might not be in "paused" state technically,
    // but the intention might be for it to stay paused.
    //
    // This should change only on "unpause".
    pub(crate) paused: bool,
    pub(crate) state: ManagedTorrentState,
    pub(crate) only_files: Option<Vec<usize>>,
    // The caller's piece window, kept here so that a chunk tracker built later
    // (initial check, restart after an error) gets it too. None: no window.
    pub(crate) piece_window: Option<Vec<Range<u32>>>,
}

#[derive(Default)]
pub(crate) struct ManagedTorrentOptions {
    pub force_tracker_interval: Option<Duration>,
    pub peer_connect_timeout: Option<Duration>,
    pub peer_read_write_timeout: Option<Duration>,
    pub peer_max_request_window: Option<usize>,
    /// How the encrypted handshake is treated on this torrent's connections.
    pub peer_encryption: crate::mse::Encryption,
    pub allow_overwrite: bool,
    pub output_folder: PathBuf,
    pub ratelimits: LimitsConfig,
    pub initial_peers: Vec<SocketAddr>,
    pub peer_limit: Option<usize>,
    pub stream_read_ahead_bytes: Option<u64>,
    pub keep_peers_when_window_complete: bool,
    #[cfg(feature = "disable-upload")]
    pub _disable_upload: bool,
}

impl ManagedTorrentOptions {
    #[cfg(feature = "disable-upload")]
    pub fn disable_upload(&self) -> bool {
        self._disable_upload
    }

    #[cfg(not(feature = "disable-upload"))]
    pub const fn disable_upload(&self) -> bool {
        false
    }
}

// Torrent bencodee "info" + some precomputed fields based on it for frequent access.
pub struct TorrentMetadata {
    pub info: ValidatedTorrentMetaV1Info<ByteBufOwned>,
    pub torrent_bytes: Bytes,
    pub info_bytes: Bytes,
    pub file_infos: FileInfos,
}

impl TorrentMetadata {
    pub(crate) fn new(
        info: ValidatedTorrentMetaV1Info<ByteBufOwned>,
        torrent_bytes: Bytes,
        info_bytes: Bytes,
    ) -> anyhow::Result<Self> {
        let file_infos = info
            .iter_file_details_ext()
            .map(|fd| {
                Ok::<_, anyhow::Error>(FileInfo {
                    relative_filename: fd.details.filename.to_pathbuf(),
                    offset_in_torrent: fd.offset,
                    piece_range: fd.pieces,
                    len: fd.details.len,
                    attrs: fd.details.attrs(),
                })
            })
            .collect::<anyhow::Result<Vec<FileInfo>>>()?;

        Ok(Self {
            info,
            torrent_bytes,
            info_bytes,
            file_infos,
        })
    }

    pub fn lengths(&self) -> &Lengths {
        self.info.lengths()
    }
}

/// Common information about torrent shared among all possible states.
///
// The reason it's not inlined into ManagedTorrent is to break the Arc cycle:
// ManagedTorrent contains the current torrent state, which in turn needs access to a bunch
// of stuff, but it shouldn't access the state.
pub struct ManagedTorrentShared {
    pub id: TorrentId,
    pub info_hash: Id20,
    pub(crate) spawner: BlockingSpawner,
    pub trackers: HashSet<url::Url>,
    pub peer_id: Id20,
    pub span: tracing::Span,
    pub(crate) options: ManagedTorrentOptions,
    pub(crate) connector: Arc<StreamConnector>,
    pub(crate) tunnels: crate::tunnels::TunnelPool,
    pub(crate) requests: parking_lot::RwLock<()>,
    pub(crate) urgent: parking_lot::Mutex<crate::urgent::Urgent>,
    /// What was done about peers, for the stream's status.
    pub(crate) peer_policy: crate::peer_policy::PeerPolicyCounters,
    /// The failed copies of pieces not yet found good again, block by
    /// block, with who sent each.
    pub(crate) suspects: parking_lot::Mutex<crate::smart_ban::Suspects>,
    /// Strikes against the senders of bad blocks, and those banned, for as
    /// long as the torrent is in this session.
    pub(crate) strikes: parking_lot::Mutex<crate::smart_ban::Strikes>,
    /// Tunnels removed because a bad block came through them, not yet
    /// replaced by whoever opens the tunnels.
    pub(crate) replaced: std::sync::atomic::AtomicUsize,
    pub(crate) disk_writes: parking_lot::Mutex<HashSet<ValidPieceIndex>>,
    pub(crate) storage_factory: BoxStorageFactory,
    pub(crate) session: Weak<Session>,

    // "dn" from magnet link
    pub(crate) magnet_name: Option<String>,

    pub(crate) client_name_and_version: String,
}

impl ManagedTorrentShared {
    pub(crate) fn client_name_and_version(&self) -> &str {
        &self.client_name_and_version
    }
}

pub struct ManagedTorrent {
    // Static torrent configuration that doesn't change.
    pub shared: Arc<ManagedTorrentShared>,
    // Torrent metadata. Maybe be None when the magnet is resolving (not implemented yet)
    pub metadata: ArcSwapOption<TorrentMetadata>,
    pub(crate) state_change_notify: Notify,
    pub(crate) locked: RwLock<ManagedTorrentLocked>,
}

impl ManagedTorrent {
    pub fn set_urgent(&self, cfg: crate::UrgentConfig) -> anyhow::Result<()> {
        let mut g = self.locked.write();
        match &mut g.state {
            ManagedTorrentState::Live(live) => live.set_urgent(cfg),
            ManagedTorrentState::Paused(paused) => {
                let _requests = self.shared.requests.write();
                let _disk = self.shared.disk_writes.lock();
                let (sizes, held) = validate_urgent(&cfg, &paused.chunk_tracker)?;
                let mut urgent = self.shared.urgent.lock();
                if urgent.same_plan(&cfg) {
                    urgent.set_urgency(cfg.urgency);
                    return Ok(());
                }
                for &piece in &cfg.pieces {
                    if !urgent.contains(piece) {
                        paused.chunk_tracker.mark_piece_broken_if_not_have(paused.metadata.lengths().validate_piece_index(piece).unwrap());
                    }
                }
                urgent.replace(cfg, sizes, std::time::Instant::now());
                for piece in held { urgent.mark_held(piece); }
                Ok(())
            }
            _ => bail!("set_urgent requires an initialized torrent"),
        }
    }
    /// The window and the schedule in one step, as far as any peer can
    /// tell. A piece that comes into both goes straight to the block
    /// scheduler: it is never in the window alone, where a peer with nothing
    /// to do would take it whole.
    pub fn set_piece_window_and_urgent(
        &self,
        ranges: &[Range<u32>],
        cfg: crate::UrgentConfig,
    ) -> anyhow::Result<()> {
        {
            let g = self.locked.read();
            if let ManagedTorrentState::Live(live) = &g.state {
                return live.set_piece_window_and_urgent(ranges, cfg);
            }
        }
        // Not live: nobody is asking for anything.
        self.set_piece_window(ranges)?;
        self.set_urgent(cfg)
    }
    pub fn urgent_stats(&self) -> crate::UrgentStats { self.shared.urgent.lock().stats() }
    /// Answers turned away and dialled again, peers let go, failed checks,
    /// strikes, bans and circuits replaced, so far.
    pub fn peer_policy_stats(&self) -> crate::PeerPolicyStats {
        self.shared.peer_policy.snapshot()
    }
    /// How short the scheduler was last told the stream is.
    pub fn urgency(&self) -> crate::Urgency {
        self.shared.urgent.lock().urgency()
    }
    /// Tells the scheduler how short the stream is, and nothing else: the
    /// schedule itself is not read or handed back, so one that another
    /// thread has just replaced cannot be put back by this.
    pub fn set_urgency(&self, urgency: crate::Urgency) {
        let changed = self.shared.urgent.lock().set_urgency(urgency);
        if changed && let Some(live) = self.live() {
            live.wake_requesters();
        }
    }

    pub fn add_tunnel(
        &self,
        spec: crate::tunnels::TunnelSpec,
    ) -> anyhow::Result<crate::tunnels::TunnelId> {
        self.shared.tunnels.add(spec)
    }
    pub fn remove_tunnel(&self, id: crate::tunnels::TunnelId) -> anyhow::Result<()> {
        self.shared.tunnels.remove(id)
    }
    pub fn tunnel_stats(&self) -> Vec<crate::tunnels::TunnelStats> {
        self.shared.tunnels.stats()
    }
    /// From now on a tunnel takes at most `share` new peers (`None`: as many
    /// as it was made for), and the stream holds at most `stream` live peers
    /// over all its tunnels (`None`: no such limit). Peers already live
    /// stay; `trim_peers` lets go of those beyond the stream's limit.
    pub fn set_peer_limits(&self, share: Option<usize>, stream: Option<usize>) {
        self.shared.tunnels.set_limits(share, stream);
    }
    /// Lets go of the live peers beyond the stream's limit, keeping each
    /// tunnel's fastest up to its share and any peer that alone holds a
    /// piece the player needs. Returns how many were let go; they stay
    /// known as peers that answer and are dialled again when there is room.
    pub fn trim_peers(&self) -> usize {
        self.live().map_or(0, |live| live.trim_peers())
    }
    /// Moves peers that share a tunnel to tunnels that carry none: lets go
    /// of as many as there are such tunnels, each tunnel keeping its best up
    /// to its share. They are dialled again as peers known to answer, and
    /// only a tunnel with a free place takes them. Returns how many moved.
    pub fn spread_peers(&self) -> usize {
        self.live().map_or(0, |live| live.spread_peers())
    }
    /// The stream has a limit of live peers and holds that many.
    pub fn peers_full(&self) -> bool {
        self.shared.tunnels.full()
    }
    /// How many tunnels were removed, since the last call, because a bad
    /// block came through them. The caller opens as many new ones: the
    /// exit of such a tunnel may have changed the block.
    pub fn take_replaced_circuits(&self) -> usize {
        self.shared
            .replaced
            .swap(0, std::sync::atomic::Ordering::Relaxed)
    }

    pub fn id(&self) -> TorrentId {
        self.shared.id
    }

    pub fn name(&self) -> Option<String> {
        if let Some(m) = &*self.metadata.load() {
            return m
                .info
                .name()
                .map(|n| n.into_owned())
                .or_else(|| self.shared.magnet_name.clone());
        }
        self.shared.magnet_name.clone()
    }

    pub fn shared(&self) -> &ManagedTorrentShared {
        &self.shared
    }

    /// The resolved on-disk folder this torrent's files are written under.
    pub fn output_folder(&self) -> &Path {
        &self.shared.options.output_folder
    }

    pub fn with_metadata<R>(
        &self,
        mut f: impl FnMut(&Arc<TorrentMetadata>) -> R,
    ) -> anyhow::Result<R> {
        let r = self.metadata.load();
        let r = r.as_ref().context("torrent is not resolved")?;
        Ok(f(r))
    }

    pub fn info_hash(&self) -> Id20 {
        self.shared.info_hash
    }

    pub fn only_files(&self) -> Option<Vec<usize>> {
        self.locked.read().only_files.clone()
    }

    pub fn with_state<R>(&self, f: impl FnOnce(&ManagedTorrentState) -> R) -> R {
        f(&self.locked.read().state)
    }

    pub(crate) fn with_state_mut<R>(&self, f: impl FnOnce(&mut ManagedTorrentState) -> R) -> R {
        f(&mut self.locked.write().state)
    }

    pub(crate) fn with_chunk_tracker<R>(
        &self,
        f: impl FnOnce(&ChunkTracker) -> R,
    ) -> anyhow::Result<R> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Paused(p) => Ok(f(&p.chunk_tracker)),
            ManagedTorrentState::Live(l) => Ok(f(l
                .lock_read("chunk_tracker")
                .get_chunks()
                .context("error getting chunks")?)),
            _ => bail!("no chunk tracker, torrent neither paused nor live"),
        }
    }

    /// The bytes of file `file_id` that are held and verified without a gap
    /// from the file's start, counted in whole pieces. `None` while the torrent
    /// is neither paused nor live, or when there is no such file.
    pub fn file_contiguous_have_bytes(&self, file_id: usize) -> Option<u64> {
        let metadata = self.metadata.load_full()?;
        let file = metadata.file_infos.get(file_id)?;
        self.with_chunk_tracker(|chunks| {
            let have = chunks.get_have_pieces().as_slice();
            let lengths = chunks.get_lengths();
            let mut bytes = 0;
            for piece in file.piece_range.clone() {
                if !have.get(piece as usize).is_some_and(|bit| *bit) {
                    break;
                }
                bytes += lengths.size_of_piece_in_file(piece, file.offset_in_torrent, file.len);
            }
            bytes
        })
        .ok()
    }

    /// Get the live state if the torrent is live.
    pub fn live(&self) -> Option<Arc<TorrentStateLive>> {
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Live(live) => Some(live.clone()),
            _ => None,
        }
    }

    // Get live torrent but wait a bit until it's initialized if it is
    pub(crate) async fn live_wait_initializing(
        &self,
        duration: Duration,
    ) -> Option<Arc<TorrentStateLive>> {
        timeout(duration, self.wait_until_initialized())
            .await
            .ok()?
            .ok()?;
        self.live()
    }

    fn stop_with_error(&self, error: anyhow::Error) {
        let mut g = self.locked.write();

        match g.state.take() {
            ManagedTorrentState::Live(live) => {
                if let Err(err) = live.pause() {
                    warn!(
                        id = self.shared.id,
                        info_hash = ?self.shared.info_hash,
                        "error pausing live torrent during fatal error handling: {err:#}",
                    );
                }
            }
            ManagedTorrentState::Error(e) => {
                warn!(
                    id = self.shared.id,
                    info_hash = ?self.shared.info_hash,
                    "bug: torrent already was in error state when trying to stop it. Previous error was: {e:#}",
                );
            }
            ManagedTorrentState::None => {
                warn!(
                    id = self.shared.id,
                    info_hash = ?self.shared.info_hash,
                    "bug: torrent encountered in None state during fatal error handling"
                )
            }
            _ => {}
        };

        self.state_change_notify.notify_waiters();

        g.state = ManagedTorrentState::Error(error)
    }

    /// peer_rx: the peer stream. If start_paused=false, must be set.
    /// start_paused: if set, the torrent will initialize (check file integrity), but will not start
    pub(crate) fn start(
        self: &Arc<Self>,
        peer_rx: Option<PeerStream>,
        start_paused: bool,
    ) -> anyhow::Result<()> {
        fn _start<'a>(
            t: &'a Arc<ManagedTorrent>,
            peer_rx: Option<PeerStream>,
            start_paused: bool,
            session: Arc<Session>,
            g: Option<parking_lot::RwLockWriteGuard<'a, ManagedTorrentLocked>>,
            token: CancellationToken,
        ) -> anyhow::Result<()> {
            let mut g = g.unwrap_or_else(|| t.locked.write());

            match &g.state {
                ManagedTorrentState::Live(_) => {
                    bail!("torrent is already live");
                }
                ManagedTorrentState::Initializing(init) => {
                    let init = init.clone();
                    init.clear_pause_request();
                    if !init.try_start_check() {
                        return Ok(());
                    }

                    let t = t.clone();
                    let span = t.shared().span.clone();
                    let token = token.clone();

                    spawn_with_cancel(
                        debug_span!(parent: span.clone(), "initialize_and_start"),
                        "initialize_and_start",
                        token.clone(),
                        async move {
                            let concurrent_init_semaphore =
                                session.concurrent_initialize_semaphore.clone();
                            let _permit = concurrent_init_semaphore
                                .acquire()
                                .await
                                .context("bug: concurrent init semaphore was closed")?;

                            let check_result = init.check().await;
                            init.finish_check();

                            match check_result {
                                Ok(mut paused) => {
                                    let mut g = t.locked.write();
                                    if let ManagedTorrentState::Initializing(_) = &g.state {
                                    } else {
                                        debug!(
                                            "no need to start torrent anymore, as it switched state from initializing"
                                        );
                                        return Ok(());
                                    }
                                    if let Some(window) = &g.piece_window {
                                        paused.chunk_tracker.set_window(window);
                                    }

                                    g.state = ManagedTorrentState::Paused(paused);
                                    t.state_change_notify.notify_waiters();
                                    _start(&t, peer_rx, start_paused, session, Some(g), token)
                                }
                                Err(err) => {
                                    if init.is_pause_requested() {
                                        debug!("initial check paused");
                                        t.state_change_notify.notify_waiters();
                                        return Ok(());
                                    }

                                    let result = anyhow::anyhow!("{:?}", err);
                                    t.locked.write().state = ManagedTorrentState::Error(err);
                                    t.state_change_notify.notify_waiters();
                                    Err(result)
                                }
                            }
                        },
                    );
                    Ok(())
                }
                ManagedTorrentState::Paused(_) => {
                    if start_paused {
                        return Ok(());
                    }
                    let paused = g.state.take().assert_paused();
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    let live = TorrentStateLive::new(paused, tx, token.clone())?;
                    g.state = ManagedTorrentState::Live(live.clone());
                    t.state_change_notify.notify_waiters();

                    spawn_fatal_errors_receiver(t, rx, token);
                    if let Some(peer_rx) = peer_rx {
                        spawn_peer_adder(&live, peer_rx);
                    }
                    Ok(())
                }
                ManagedTorrentState::Error(_) => {
                    let metadata = t.metadata.load_full().expect("TODO");
                    let initializing = Arc::new(TorrentStateInitializing::new(
                        t.shared.clone(),
                        metadata.clone(),
                        g.only_files.clone(),
                        t.shared
                            .storage_factory
                            .create_and_init(t.shared(), &metadata)?,
                        true,
                    ));
                    g.state = ManagedTorrentState::Initializing(initializing.clone());
                    t.state_change_notify.notify_waiters();

                    // Recurse.
                    _start(t, peer_rx, start_paused, session, Some(g), token)
                }
                ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
            }
        }

        let session = self
            .shared
            .session
            .upgrade()
            .context("session is dead, cannot start torrent")?;
        let mut g = self.locked.write();
        g.paused = start_paused;
        let cancellation_token = session.cancellation_token().child_token();

        _start(
            self,
            peer_rx,
            start_paused,
            session,
            Some(g),
            cancellation_token,
        )
    }

    pub fn is_paused(&self) -> bool {
        self.locked.read().paused
    }

    /// Pause the torrent if it's live.
    pub(crate) fn pause(&self) -> anyhow::Result<()> {
        let mut g = self.locked.write();
        match &g.state {
            ManagedTorrentState::Live(live) => {
                let paused = live.pause()?;
                g.state = ManagedTorrentState::Paused(paused);
                g.paused = true;
                self.state_change_notify.notify_waiters();
                Ok(())
            }
            ManagedTorrentState::Initializing(init) => {
                let init = init.clone();
                g.paused = true;
                init.request_pause();
                self.state_change_notify.notify_waiters();
                Ok(())
            }
            ManagedTorrentState::Paused(_) => {
                bail!("torrent is already paused");
            }
            ManagedTorrentState::Error(_) => {
                bail!("can't pause torrent in error state")
            }
            ManagedTorrentState::None => bail!("bug: torrent is in empty state"),
        }
    }

    /// Get stats.
    pub fn stats(&self) -> TorrentStats {
        use stats::TorrentStatsState as S;
        let mut resp = TorrentStats {
            total_bytes: self
                .metadata
                .load()
                .as_ref()
                .map(|r| r.info.lengths().total_length())
                .unwrap_or_default(),
            file_progress: Vec::new(),
            state: S::Error,
            error: None,
            progress_bytes: 0,
            uploaded_bytes: 0,
            finished: false,
            live: None,
        };

        {
            let g = self.locked.read();
            match &g.state {
                ManagedTorrentState::Initializing(i) => {
                    resp.state = S::Initializing { paused: g.paused };
                    resp.progress_bytes = i.checked_bytes.load(Ordering::Relaxed);
                }
                ManagedTorrentState::Paused(p) => {
                    resp.state = S::Paused;
                    let hns = p.hns();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.file_progress = p.chunk_tracker.per_file_have_bytes().to_owned();
                }
                ManagedTorrentState::Live(l) => {
                    resp.state = S::Live;
                    let live_stats = LiveStats::from(l.as_ref());
                    let hns = l.get_hns().unwrap_or_default();
                    resp.total_bytes = hns.total();
                    resp.progress_bytes = hns.progress();
                    resp.finished = hns.finished();
                    resp.uploaded_bytes = l.get_uploaded_bytes();
                    resp.file_progress = l
                        .lock_read("file_progress")
                        .get_chunks()
                        .ok()
                        .map(|c| c.per_file_have_bytes().to_owned())
                        .unwrap_or_default();
                    resp.live = Some(live_stats);
                }
                ManagedTorrentState::Error(e) => {
                    resp.state = S::Error;
                    resp.error = Some(format!("{e:?}"))
                }
                ManagedTorrentState::None => {
                    resp.state = S::Error;
                    resp.error = Some("bug: torrent in broken \"None\" state".to_string());
                }
            }
        }

        resp
    }

    #[inline(never)]
    pub fn wait_until_initialized(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            loop {
                let done = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) => Ok(false),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                    _ => Ok(true),
                })?;
                if done {
                    return Ok(());
                }
                let _ = timeout(
                    Duration::from_millis(100),
                    self.state_change_notify.notified(),
                )
                .await;
            }
        }
        .boxed()
    }

    #[inline(never)]
    pub fn wait_until_completed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        async move {
            // TODO: rewrite, this polling is horrible
            let live = loop {
                let live = self.with_state(|s| match s {
                    ManagedTorrentState::Initializing(_) | ManagedTorrentState::Paused(_) => {
                        Ok(None)
                    }
                    ManagedTorrentState::Live(l) => Ok(Some(l.clone())),
                    ManagedTorrentState::Error(e) => bail!("{:?}", e),
                    ManagedTorrentState::None => bail!("bug: torrent state is None"),
                })?;
                if let Some(live) = live {
                    break live;
                }
                let _ = timeout(Duration::from_secs(1), self.state_change_notify.notified()).await;
            };

            live.wait_until_completed().await;
            Ok(())
        }
        .boxed()
    }

    // Returns true if needed to unpause torrent.
    // This is just implementation detail - it's easier to pause/unpause than to tinker with internals.
    pub(crate) fn update_only_files(&self, only_files: &HashSet<usize>) -> anyhow::Result<()> {
        let metadata = self.metadata.load();
        let metadata = metadata.as_ref().context("torrent is not resolved")?;
        let file_count = metadata.file_infos.len();
        for f in only_files.iter().copied() {
            if f >= file_count {
                anyhow::bail!("only_files contains invalid value {f}")
            }
        }

        // if live, need to update chunk tracker
        // - if already finished: need to pause, then unpause (to reopen files etc)
        // if paused, need to update chunk tracker

        let mut g = self.locked.write();
        match &mut g.state {
            ManagedTorrentState::Initializing(_) => bail!("can't update initializing torrent"),
            ManagedTorrentState::Error(_) => {}
            ManagedTorrentState::None => {}
            ManagedTorrentState::Paused(p) => {
                p.update_only_files(only_files)?;
            }
            ManagedTorrentState::Live(l) => {
                l.update_only_files(only_files)?;
            }
        };

        g.only_files = Some(only_files.iter().copied().collect());
        Ok(())
    }

    /// Pieces the engine may fetch, as half-open ranges of piece indices of the
    /// whole torrent, on top of the file selection. Replaces the previous window.
    /// Empty ranges are ignored and ends past the torrent clamped; no ranges at all
    /// means nothing may be fetched. Takes effect on the next piece a peer asks
    /// for: pieces in flight outside it are cancelled and their partial data
    /// dropped. Pieces already held stay held.
    pub fn set_piece_window(&self, ranges: &[Range<u32>]) -> anyhow::Result<()> {
        self.update_piece_window(Some(ranges.to_vec()))
    }

    /// Remove the piece window: every selected piece may be fetched again.
    pub fn clear_piece_window(&self) -> anyhow::Result<()> {
        self.update_piece_window(None)
    }

    fn update_piece_window(&self, window: Option<Vec<Range<u32>>>) -> anyhow::Result<()> {
        let mut g = self.locked.write();
        match &mut g.state {
            ManagedTorrentState::Paused(p) => {
                let mut dirty = self.shared.disk_writes.lock();
                match &window {
                    Some(w) => p.chunk_tracker.set_window(w),
                    None => p.chunk_tracker.clear_window(),
                }
                let partial: Vec<_> = dirty
                    .iter()
                    .copied()
                    .filter(|piece| {
                        !p.chunk_tracker.is_in_window(*piece)
                            && !p.chunk_tracker.is_piece_have(*piece)
                    })
                    .collect();
                for piece in partial {
                    let lengths = p.metadata.lengths();
                    p.files.release_piece(
                        piece,
                        lengths.piece_offset(piece),
                        lengths.piece_length(piece),
                    )?;
                    dirty.remove(&piece);
                }
            }
            ManagedTorrentState::Live(l) => l.set_piece_window(window.as_deref())?,
            // Applied when the initial check builds the chunk tracker.
            ManagedTorrentState::Initializing(_)
            | ManagedTorrentState::Error(_)
            | ManagedTorrentState::None => {}
        }
        g.piece_window = window;
        Ok(())
    }

    /// Drop verified pieces: their "have" bits are cleared, their data is released by the storage,
    /// and they are fetched again if a later window includes them. Pieces being read by an open stream are refused.
    ///
    /// `pieces` are torrent piece indices. One past the torrent is an error, and then
    /// nothing is forgotten. Pieces not held (missing, or in flight) are skipped. A
    /// piece under an open stream's position, or the one after it, is kept: the rest are
    /// still forgotten, and the error is a [`PiecesRefused`]. Returns the bytes of the
    /// pieces forgotten. Works live and paused.
    pub fn forget_pieces(&self, pieces: &[u32]) -> anyhow::Result<u64 /* bytes released */> {
        let mut g = self.locked.write();
        let (forgotten, released) = match &mut g.state {
            ManagedTorrentState::Paused(p) => {
                let _disk = self.shared.disk_writes.lock();
                let lengths = p.metadata.lengths();
                let being_read = |x| p.streams.is_being_read(x, lengths);
                let forgotten =
                    p.chunk_tracker
                        .forget_pieces(pieces, &p.metadata.file_infos, being_read)?;
                for piece in &forgotten.forgotten { self.shared.urgent.lock().hash_failed(piece.get()); }
                if !forgotten.forgotten.is_empty() {
                    p.chunk_tracker.get_have_pieces_mut().flush(false)?;
                }
                let released = release_forgotten(&*p.files, lengths, &forgotten.forgotten)?;
                (forgotten, released)
            }
            ManagedTorrentState::Live(l) => l.forget_pieces(pieces)?,
            s => bail!(
                "forget_pieces: torrent neither paused nor live ({})",
                s.name()
            ),
        };
        drop(g);
        debug!(
            id = self.id(),
            forgotten = forgotten.forgotten.len(),
            refused = forgotten.refused,
            released,
            "forgot pieces"
        );
        if forgotten.refused > 0 {
            return Err(PiecesRefused {
                refused: forgotten.refused,
                released_bytes: released,
            }
            .into());
        }
        Ok(released)
    }

    /// A held, verified piece, read back from storage and checked against its
    /// hash once more. An error for a piece that is not held: the place of a
    /// forgotten piece is a hole, and a hole reads as zeros. The read blocks;
    /// call it from a blocking thread. Works live and paused.
    pub fn read_piece(&self, index: u32) -> anyhow::Result<Vec<u8>> {
        // Live, no lock is held while the piece is read and hashed: every
        // block's bookkeeping and every change of the schedule would wait
        // behind it. The hash guards the read instead: a piece forgotten or
        // rewritten meanwhile does not match and is refused.
        if let Some(live) = self.live() {
            return live.read_piece(index);
        }
        let g = self.locked.read();
        match &g.state {
            ManagedTorrentState::Paused(p) => {
                let piece = p
                    .metadata
                    .lengths()
                    .validate_piece_index(index)
                    .context("the piece index is not in the torrent")?;
                anyhow::ensure!(p.chunk_tracker.is_piece_have(piece), "the piece is not held");
                crate::file_ops::FileOps::new(&p.metadata.info, &*p.files, &p.metadata.file_infos)
                    .read_piece(piece)
            }
            ManagedTorrentState::Live(l) => l.read_piece(index),
            s => bail!("read_piece: torrent neither paused nor live ({})", s.name()),
        }
    }

    /// The pieces in `range` (torrent piece indices) that are held and verified.
    /// `None` while the torrent is neither paused nor live.
    pub fn have_pieces_in(&self, range: Range<u32>) -> Option<Vec<u32>> {
        self.with_chunk_tracker(|chunks| {
            let have = chunks.get_have_pieces().as_slice();
            range
                .filter(|p| have.get(*p as usize).is_some_and(|b| *b))
                .collect()
        })
        .ok()
    }
}

/// ManagedTorrent::forget_pieces() kept some pieces because open streams are reading
/// them. The others asked for were forgotten.
#[derive(Debug)]
pub struct PiecesRefused {
    /// How many pieces were kept.
    pub refused: usize,
    /// The bytes of the pieces that were forgotten.
    pub released_bytes: u64,
}

impl std::fmt::Display for PiecesRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} piece(s) not forgotten: an open stream is reading them ({} bytes of the others released)",
            self.refused, self.released_bytes
        )
    }
}

impl std::error::Error for PiecesRefused {}

/// Storage reclamation failed after safe logical invalidation. The reported
/// successful bytes were released; failed pieces remain logically missing.
#[derive(Debug)]
pub struct StorageReleaseFailed {
    pub released_bytes: u64,
    pub failed_pieces: Vec<u32>,
}
impl std::fmt::Display for StorageReleaseFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "storage release failed for {} piece(s) after {} bytes released",
            self.failed_pieces.len(),
            self.released_bytes
        )
    }
}
impl std::error::Error for StorageReleaseFailed {}
fn release_forgotten(
    files: &dyn TorrentStorage,
    lengths: &Lengths,
    pieces: &[ValidPieceIndex],
) -> anyhow::Result<u64> {
    let mut bytes = 0;
    let mut failed = Vec::new();
    for piece in pieces {
        let len = lengths.piece_length(*piece);
        match files.release_piece(*piece, lengths.piece_offset(*piece), len) {
            Ok(()) => bytes += len as u64,
            Err(_) => failed.push(piece.get()),
        }
    }
    if !failed.is_empty() {
        return Err(StorageReleaseFailed {
            released_bytes: bytes,
            failed_pieces: failed,
        }
        .into());
    }
    Ok(bytes)
}

pub type ManagedTorrentHandle = Arc<ManagedTorrent>;

fn spawn_fatal_errors_receiver(
    state: &Arc<ManagedTorrent>,
    rx: tokio::sync::oneshot::Receiver<anyhow::Error>,
    token: CancellationToken,
) {
    let span = state.shared.span.clone();
    let id = state.shared.id;
    let info_hash = state.shared.info_hash;
    let state = Arc::downgrade(state);
    spawn_with_cancel::<&'static str>(
        debug_span!(parent: span, "fatal_errors_receiver"),
        "fatal_errors_receiver",
        token,
        async move {
            let e = match rx.await {
                Ok(e) => e,
                Err(_) => return Ok(()),
            };
            if let Some(state) = state.upgrade() {
                state.stop_with_error(e);
            } else {
                warn!(
                    ?id,
                    ?info_hash,
                    "tried to stop the torrent with error, but couldn't upgrade the arc"
                );
            }
            Ok(())
        },
    );
}

fn spawn_peer_adder(live: &Arc<TorrentStateLive>, mut peer_rx: PeerStream) {
    live.spawn(
        debug_span!(parent: live.torrent().span.clone(), "external_peer_adder"),
        format!("[{}]external_peer_adder", live.shared.id),
        {
            let live = live.clone();
            async move {
                let live = {
                    let weak = Arc::downgrade(&live);
                    drop(live);
                    weak
                };

                loop {
                    match timeout(Duration::from_secs(5), peer_rx.next()).await {
                        Ok(Some(peer)) => {
                            trace!(?peer, "received peer");
                            let live = match live.upgrade() {
                                Some(live) => live,
                                None => return Ok(()),
                            };
                            live.add_peer_if_not_seen(peer)?;
                        }
                        Ok(None) => {
                            debug!("peer_rx closed, closing peer adder");
                            return Ok(());
                        }
                        // If timeout, check if the torrent is live.
                        Err(_) if live.strong_count() == 0 => {
                            debug!("timed out waiting for peers, torrent isn't live, closing peer adder");
                            return Ok(());
                        }
                        Err(_) => continue,
                    }
                }
            }
        },
    );
}

#[cfg(test)]
mod reclamation_tests {
    use super::*;
    #[test]
    fn release_failure_reports_partial_progress_and_failed_pieces() {
        let storage = crate::storage::test_util::Probe::default();
        let lengths = crate::storage::test_util::lengths();
        let pieces: Vec<_> = (0..2)
            .map(|i| lengths.validate_piece_index(i).unwrap())
            .collect();
        storage.fail_releases.lock().insert(1);
        let err = release_forgotten(&storage, &lengths, &pieces).unwrap_err();
        let failure = err.downcast_ref::<StorageReleaseFailed>().unwrap();
        assert_eq!(
            failure.released_bytes,
            lengths.piece_length(pieces[0]) as u64
        );
        assert_eq!(failure.failed_pieces, [1]);
    }
}

/// Each scheduled piece's block sizes.
type BlockSizes=std::collections::BTreeMap<u32,Vec<u32>>;
/// The block sizes of each scheduled piece, and which of the pieces are held already.
fn validate_urgent(cfg:&crate::UrgentConfig,chunks:&ChunkTracker)->anyhow::Result<(BlockSizes,Vec<u32>)> {
    anyhow::ensure!(cfg.near.saturating_add(cfg.pinned).saturating_add(cfg.spare)<=cfg.pieces.len(),"the near zone, the pinned pieces and the spare work are longer than the scheduled pieces");
    anyhow::ensure!(cfg.min_tunnels>0 && !cfg.block_timeout.is_zero(),"urgent tunnel count and timeout must be positive");
    let mut sizes=std::collections::BTreeMap::new();
    let mut held=Vec::new();
    for &p in &cfg.pieces {
        let piece=chunks.get_lengths().validate_piece_index(p).context("urgent piece is outside the torrent")?;
        anyhow::ensure!(chunks.has_window() && chunks.is_in_window(piece),"urgent piece is outside the piece window");
        anyhow::ensure!(sizes.insert(p,chunks.get_lengths().iter_chunk_infos(piece).map(|c|c.size).collect()).is_none(),"duplicate urgent piece");
        if chunks.is_piece_have(piece) {held.push(p);}
    }
    Ok((sizes,held))
}
