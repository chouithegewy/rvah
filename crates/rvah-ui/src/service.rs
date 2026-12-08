use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rvah_addon_host::{Companion, CompanionError, Manifest};
use rvah_addon_sdk::{AddonErrorCode, Page, Protocol, Release, SourceKind, SourceRequest};
use rvah_auth::{DeviceCodeState, Redactor};
use rvah_core::{
    AppCore, CoreError, ErrorClass, PlaybackCapabilities, PreparedPlayback, ReleasesSink,
    SourcesDone,
};

use crate::sources::{self, Tries, TryError};
use crate::watched::{WatchedCompanion, COMPANION_MISSING, COMPANION_SILENT};
use rvah_data::{AddonRecord, DiagnosticEvent, FavoriteRecord, WatchState};
use rvah_player::{PlayerBackend, PlayerState};

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerCommand {
    Play,
    Pause,
    Stop,
    Seek(f64),
    Volume(f32),
    /// Select a subtitle track by index (`None` = off).
    Subtitle(Option<usize>),
}

/// Everything the UI can ask of the domain core.
#[derive(Debug, Clone, PartialEq)]
pub enum CoreRequest {
    LoadHome,
    Browse {
        addon_id: String,
        path: Option<String>,
        cursor: Option<String>,
    },
    Search {
        addon_id: Option<String>,
        query: String,
    },
    Play {
        addon_id: String,
        item_id: String,
    },
    /// A title was chosen: find its sources when a sources add-on and a
    /// debrid add-on are enabled, else play it as [`CoreRequest::Play`].
    OpenTitle {
        addon_id: String,
        item_id: String,
        title: String,
    },
    /// Play the release with this info hash from the list shown, or the
    /// next one that will play.
    PlayRelease {
        info_hash: String,
        /// How often the Sources screen had been left when this was
        /// chosen: a choice from before a leave is not taken up.
        leave: u64,
    },
    /// The Sources screen was left.
    LeaveSources,
    /// The sources search has something new (sent by its own thread).
    SourcesProgress,
    Player(PlayerCommand),
    TickPlayback,
    LoadPermissions {
        addon_id: String,
    },
    RevokePermissions {
        addon_id: String,
    },
    GrantPermissions {
        addon_id: String,
    },
    SetEnabled {
        addon_id: String,
        enabled: bool,
    },
    LoadSettings {
        addon_id: String,
    },
    SaveSetting {
        addon_id: String,
        key: String,
        value: String,
    },
    LoadDiagnostics,
    ExportDiagnostics {
        path: PathBuf,
    },
    AddFavorite {
        addon_id: String,
        item_id: String,
        title: String,
    },
    RemoveFavorite {
        addon_id: String,
        item_id: String,
    },
    StartAuth {
        addon_id: String,
    },
    PollAuth,
    /// Verify a package's signature and show its permission grant (UC-01).
    PreviewInstall {
        pkg: PathBuf,
        pubkey: PathBuf,
    },
    /// User approved the previewed grant: install (or update) the package.
    ConfirmInstall {
        pkg: PathBuf,
        pubkey: PathBuf,
    },
    Shutdown,
}

/// One editable setting: manifest schema merged with the stored value.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingEntry {
    pub key: String,
    pub value: String,
    pub value_type: String,
    pub options: Vec<String>,
}

/// One release on the Sources screen.
#[derive(Debug, Clone, PartialEq)]
pub struct ReleaseRow {
    pub info_hash: String,
    pub name: String,
    /// Resolution, size, seeders and where it was found.
    pub line: String,
    /// Why it did not play, or was refused before.
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackSnapshot {
    pub state: PlayerState,
    pub position_secs: f64,
    pub duration_secs: Option<f64>,
}

/// Everything the core reports back to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum CoreEvent {
    Home {
        addons: Vec<AddonRecord>,
        favorites: Vec<FavoriteRecord>,
        recents: Vec<WatchState>,
    },
    Page {
        addon_id: String,
        path: Option<String>,
        page: Page,
    },
    SearchResults {
        results: Vec<(String, Result<Page, String>)>,
    },
    PlaybackStarted {
        session_id: u64,
        addon_id: String,
        item_id: String,
        url: String,
        /// Labels of the source's subtitle tracks, for the UI selector.
        subtitles: Vec<String>,
    },
    Playback(PlaybackSnapshot),
    /// A title's releases, as far as they are found.
    Sources {
        title: String,
        rows: Vec<ReleaseRow>,
        searching: bool,
        /// Why the search or the last choice ended, when it was not for one release.
        note: Option<String>,
    },
    /// What a start is waiting for.
    Preparing {
        line: String,
    },
    /// What the companion stream that plays is doing, line by line.
    StreamDetails {
        lines: Vec<String>,
    },
    Permissions {
        addon_id: String,
        granted_json: Option<String>,
    },
    Settings {
        addon_id: String,
        entries: Vec<SettingEntry>,
    },
    Diagnostics {
        events: Vec<DiagnosticEvent>,
    },
    Exported {
        path: PathBuf,
    },
    Auth {
        status: String,
        user_code: Option<String>,
        verification_url: Option<String>,
    },
    /// Signature-verified permission grant, awaiting the user's decision.
    InstallPreview {
        id: String,
        version: String,
        network: Vec<String>,
        storage_bytes: u64,
        secrets: Vec<String>,
    },
    Installed {
        id: String,
        version: String,
    },
    Failed {
        context: String,
        message: String,
        class: ErrorClass,
        retryable: bool,
    },
}

/// The UI's grip on the core thread.
pub struct CoreHandle {
    pub requests: Sender<CoreRequest>,
    pub events: Receiver<CoreEvent>,
    /// How often the Sources screen has been left. The service thread is
    /// busy while it waits for a start and reads no request until that has
    /// ended: it reads this instead, and ends the wait when it has grown.
    pub leaves: Arc<AtomicU64>,
    /// Gone with the handle: the service ends when nobody holds it.
    _alive: Arc<()>,
    /// Hears when the service has ended.
    ended: Receiver<()>,
}

impl CoreHandle {
    /// End the service and wait, briefly, until it has stopped what plays:
    /// a program that ends at once would leave a stream running at the
    /// companion.
    pub fn shutdown(&self) {
        let _ = self.requests.send(CoreRequest::Shutdown);
        let _ = self.ended.recv_timeout(Duration::from_secs(3));
    }
}

impl Drop for CoreHandle {
    /// Whoever let go of the handle (the app, a start that failed before a
    /// window opened, a test) need not have shut the service down: it ends
    /// here, and its player with it. Tests that started a real player left
    /// its process running after them.
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Builds the runtime + host bridge for a freshly installed add-on so it is
/// usable without restarting the app. Args: addon id, declared capabilities.
pub type RuntimeFactory = Box<
    dyn Fn(
            &str,
            &[String],
        ) -> (
            Box<dyn rvah_addon_host::AddonRuntime>,
            std::sync::Arc<dyn rvah_addon_sdk::HostApi>,
        ) + Send,
>;

/// Runs `AppCore` on a dedicated thread so the UI never blocks on SQLite,
/// add-on invocations, or player IPC.
pub struct CoreService<B: PlayerBackend> {
    core: AppCore<B>,
    /// Add-on whose device-code sign-in the Sign-in screen is showing.
    auth: Option<String>,
    events: Sender<CoreEvent>,
    runtime_factory: Option<RuntimeFactory>,
    /// The way back into this thread, for the sources search's own.
    requests: Sender<CoreRequest>,
    /// The companion on this machine, when there is a way to one.
    companion: Option<Arc<WatchedCompanion>>,
    leaves: Arc<AtomicU64>,
    /// The count of leaves the choice being tried was made under.
    chosen_under: u64,
    /// When the stream's details were last asked for, and whether the
    /// companion still answers for it.
    details_asked: Instant,
    details_answered: bool,
    /// The title whose sources are shown.
    sources: Option<SourcesSession>,
    found: Arc<Mutex<Found>>,
    searches: u64,
    /// The companion stream that plays.
    stream: Option<String>,
}

/// What the Sources screen is about.
struct SourcesSession {
    search: u64,
    debrid_id: String,
    /// The title the releases are for: its add-on and its id there.
    title: (String, String),
    heading: String,
    season: Option<u32>,
    episode: Option<u32>,
    runtime_secs: Option<u32>,
    releases: Vec<Release>,
    /// Refused before, by info hash, and why.
    refused: HashMap<String, String>,
    /// Tried in this session without playing, and why.
    tried: HashMap<String, String>,
    searching: bool,
    note: Option<String>,
}

/// What a sources search has to hand over, with the search it belongs to.
#[derive(Default)]
struct Found {
    partial: Option<(u64, Vec<Release>)>,
    done: Option<(u64, SourcesDone)>,
}

/// A stream with no file after this long is a failed release.
const COMPANION_START_LIMIT: Duration = Duration::from_secs(60);
/// How often its status is read while a start is awaited.
const COMPANION_POLL: Duration = Duration::from_millis(250);
/// How often the stream's details are read while it plays.
const DETAILS_EVERY: Duration = Duration::from_secs(1);
/// How often the service looks whether the app is still there, when
/// nothing is asked of it.
const ALIVE_CHECK: Duration = Duration::from_millis(500);

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl<B: PlayerBackend + Send + 'static> CoreService<B> {
    pub fn spawn(core: AppCore<B>) -> CoreHandle {
        Self::spawn_with(core, None)
    }

    pub fn spawn_with(core: AppCore<B>, runtime_factory: Option<RuntimeFactory>) -> CoreHandle {
        Self::spawn_full(core, runtime_factory, None)
    }

    /// [`CoreService::spawn_with`], and the way to the companion on this
    /// machine: with it, releases can be played through the companion.
    pub fn spawn_full(
        core: AppCore<B>,
        runtime_factory: Option<RuntimeFactory>,
        companion: Option<Arc<WatchedCompanion>>,
    ) -> CoreHandle {
        let (req_tx, req_rx) = channel::<CoreRequest>();
        let (event_tx, event_rx) = channel::<CoreEvent>();
        let leaves = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(());
        let (ended_tx, ended_rx) = channel::<()>();
        let (requests, left, app) = (req_tx.clone(), leaves.clone(), Arc::downgrade(&alive));
        std::thread::spawn(move || {
            let mut service = CoreService {
                core,
                auth: None,
                events: event_tx,
                runtime_factory,
                requests,
                companion,
                leaves: left,
                chosen_under: 0,
                details_asked: Instant::now(),
                details_answered: true,
                sources: None,
                found: Arc::default(),
                searches: 0,
                stream: None,
            };
            // The thread holds a sender to its own channel (for the search's
            // thread), so the channel never closes by itself: the app going
            // away is noticed by its handle being gone.
            loop {
                match req_rx.recv_timeout(ALIVE_CHECK) {
                    Ok(CoreRequest::Shutdown) => break,
                    Ok(request) => service.handle(request),
                    Err(RecvTimeoutError::Timeout) if app.upgrade().is_some() => {}
                    Err(_) => break,
                }
            }
            // Nobody watches any more: neither the stream nor the player goes on.
            service.leave_stream();
            let _ = service.core.stop_desktop_playback();
            // The core goes, and its player with it, before the end is said:
            // a program that ends on hearing it would leave the player's
            // process running.
            drop(service);
            let _ = ended_tx.send(());
        });
        CoreHandle {
            requests: req_tx,
            events: event_rx,
            leaves,
            _alive: alive,
            ended: ended_rx,
        }
    }

    fn send(&self, event: CoreEvent) {
        let _ = self.events.send(event);
    }

    fn fail(&self, context: &str, err: CoreError) {
        self.send(CoreEvent::Failed {
            context: context.to_string(),
            message: err.to_string(),
            class: err.class(),
            retryable: err.retryable(),
        });
    }

    fn snapshot(&self) -> PlaybackSnapshot {
        PlaybackSnapshot {
            state: self.core.player.state(),
            position_secs: self.core.player.position_secs(),
            duration_secs: self.core.player.duration_secs(),
        }
    }

    fn handle(&mut self, request: CoreRequest) {
        match request {
            CoreRequest::LoadHome => self.load_home(),
            CoreRequest::Browse {
                addon_id,
                path,
                cursor,
            } => match self.core.browse(&addon_id, path.clone(), cursor) {
                Ok(page) => self.send(CoreEvent::Page {
                    addon_id,
                    path,
                    page,
                }),
                Err(e) => self.fail("browse", e),
            },
            CoreRequest::Search { addon_id, query } => {
                let results = match addon_id {
                    Some(id) => vec![(
                        id.clone(),
                        self.core
                            .search(&id, &query, None)
                            .map_err(|e| e.to_string()),
                    )],
                    None => self
                        .core
                        .search_all(&query)
                        .into_iter()
                        .map(|(id, r)| (id, r.map_err(|e| e.to_string())))
                        .collect(),
                };
                self.send(CoreEvent::SearchResults { results });
            }
            CoreRequest::Play { addon_id, item_id } => {
                // Whatever played makes way, and with it its stream; and
                // this title has no list: the one before's is not shown again.
                self.leave_stream();
                self.sources = None;
                match self.core.resolve_and_play(&addon_id, &item_id) {
                    Ok(session) => {
                        if let Err(e) = self.core.player.play() {
                            return self.fail("play", CoreError::Player(e));
                        }
                        let subtitles = session
                            .source
                            .subtitles
                            .iter()
                            .map(|t| t.label.clone().unwrap_or_else(|| t.lang.clone()))
                            .collect();
                        self.send(CoreEvent::PlaybackStarted {
                            session_id: session.id.0,
                            addon_id: session.addon_id,
                            item_id: session.item_id,
                            url: session.source.url,
                            subtitles,
                        });
                        self.send(CoreEvent::Playback(self.snapshot()));
                    }
                    Err(e) => self.fail("play", e),
                }
            }
            CoreRequest::Player(cmd) => {
                let result = match cmd {
                    PlayerCommand::Play => self.core.player.play(),
                    PlayerCommand::Pause => self.core.player.pause(),
                    PlayerCommand::Stop => {
                        self.leave_stream();
                        return match self.core.stop_desktop_playback() {
                            Ok(()) => self.send(CoreEvent::Playback(self.snapshot())),
                            Err(e) => self.fail("player", e),
                        };
                    }
                    PlayerCommand::Seek(secs) => self.core.player.seek(secs),
                    PlayerCommand::Volume(v) => self.core.player.set_volume(v),
                    PlayerCommand::Subtitle(index) => self.core.player.select_subtitle(index),
                };
                if let Err(e) = result {
                    self.fail("player", CoreError::Player(e));
                }
                self.send(CoreEvent::Playback(self.snapshot()));
            }
            CoreRequest::TickPlayback => {
                match self.core.tick_playback() {
                    Ok(_) => self.send(CoreEvent::Playback(self.snapshot())),
                    Err(e) => self.fail("playback", e),
                }
                // A film that has ended, or failed, needs its stream no longer.
                if matches!(
                    self.core.player.state(),
                    PlayerState::Ended | PlayerState::Error | PlayerState::Idle
                ) {
                    self.leave_stream();
                }
                self.stream_details();
            }
            CoreRequest::OpenTitle {
                addon_id,
                item_id,
                title,
            } => self.open_title(addon_id, item_id, title),
            CoreRequest::PlayRelease { info_hash, leave } => self.play_release(&info_hash, leave),
            CoreRequest::LeaveSources => self.sources = None,
            CoreRequest::SourcesProgress => self.sources_progress(),
            CoreRequest::LoadPermissions { addon_id } => self.load_permissions(&addon_id),
            CoreRequest::RevokePermissions { addon_id } => {
                if let Err(e) = self.core.revoke_permissions(&addon_id) {
                    return self.fail("permissions", e);
                }
                self.load_permissions(&addon_id);
            }
            CoreRequest::GrantPermissions { addon_id } => {
                if let Err(e) = self.core.grant_permissions(&addon_id) {
                    return self.fail("permissions", e);
                }
                self.load_permissions(&addon_id);
            }
            CoreRequest::SetEnabled { addon_id, enabled } => {
                let result = if enabled {
                    self.core.manager.enable(&addon_id)
                } else {
                    self.core.manager.disable(&addon_id)
                };
                match result {
                    Ok(()) => self.load_home(),
                    Err(e) => self.fail("addons", CoreError::Data(e.to_string())),
                }
            }
            CoreRequest::LoadSettings { addon_id } => self.load_settings(&addon_id),
            CoreRequest::SaveSetting {
                addon_id,
                key,
                value,
            } => {
                if let Err(e) = self.core.db().set_setting(&addon_id, &key, &value) {
                    return self.fail("settings", e.into());
                }
                self.load_settings(&addon_id);
            }
            CoreRequest::LoadDiagnostics => match self.core.db().recent_events(100) {
                Ok(events) => self.send(CoreEvent::Diagnostics { events }),
                Err(e) => self.fail("diagnostics", e.into()),
            },
            CoreRequest::ExportDiagnostics { path } => self.export_diagnostics(path),
            CoreRequest::AddFavorite {
                addon_id,
                item_id,
                title,
            } => match self.core.favorites_add(&addon_id, &item_id, &title) {
                Ok(()) => self.load_home(),
                Err(e) => self.fail("favorites", e),
            },
            CoreRequest::RemoveFavorite { addon_id, item_id } => {
                match self.core.favorites_remove(&addon_id, &item_id) {
                    Ok(()) => self.load_home(),
                    Err(e) => self.fail("favorites", e),
                }
            }
            CoreRequest::StartAuth { addon_id } => match self.core.auth_begin(&addon_id) {
                Ok(prompt) => {
                    self.auth = Some(addon_id);
                    self.send(CoreEvent::Auth {
                        status: "pending".into(),
                        user_code: Some(prompt.user_code),
                        verification_url: Some(prompt.verification_url),
                    });
                }
                Err(e) => self.fail("auth", e),
            },
            CoreRequest::PollAuth => {
                let Some(addon_id) = self.auth.clone() else {
                    return;
                };
                // The core paces polls to the provider's interval.
                match self.core.auth_poll(&addon_id) {
                    Ok(state) => self.send_auth_state(&state),
                    Err(e) => self.fail("auth", e),
                }
            }
            CoreRequest::PreviewInstall { pkg, pubkey } => self.preview_install(&pkg, &pubkey),
            CoreRequest::ConfirmInstall { pkg, pubkey } => self.confirm_install(&pkg, &pubkey),
            CoreRequest::Shutdown => {}
        }
    }

    /// Load and check everything needed to trust a package file:
    /// pinned pubkey (hex), detached signature (`<pkg>.sig`, hex), signature
    /// verification — nothing is parsed before this passes (TC-SEC-001).
    fn verify_pkg(
        pkg: &std::path::Path,
        pubkey: &std::path::Path,
    ) -> Result<
        (
            rvah_addon_host::Manifest,
            [u8; 64],
            ed25519_dalek::VerifyingKey,
        ),
        String,
    > {
        let key_hex = std::fs::read_to_string(pubkey)
            .map_err(|e| format!("read {}: {e}", pubkey.display()))?;
        let key_bytes: [u8; 32] = hex::decode(key_hex.trim())
            .map_err(|e| format!("pubkey: {e}"))?
            .try_into()
            .map_err(|_| "pubkey must be 32 bytes".to_string())?;
        let key = ed25519_dalek::VerifyingKey::from_bytes(&key_bytes)
            .map_err(|e| format!("pubkey: {e}"))?;
        let sig_path = format!("{}.sig", pkg.display());
        let sig_hex =
            std::fs::read_to_string(&sig_path).map_err(|e| format!("read {sig_path}: {e}"))?;
        let sig: [u8; 64] = hex::decode(sig_hex.trim())
            .map_err(|e| format!("signature: {e}"))?
            .try_into()
            .map_err(|_| "signature must be 64 bytes".to_string())?;
        rvah_addon_host::verify_package(pkg, &sig, &key).map_err(|e| e.to_string())?;
        let manifest_bytes =
            rvah_addon_host::read_package_file(pkg, "manifest.toml").map_err(|e| e.to_string())?;
        let manifest =
            Manifest::parse(&String::from_utf8(manifest_bytes).map_err(|e| e.to_string())?)
                .map_err(|e| format!("invalid manifest: {e}"))?;
        Ok((manifest, sig, key))
    }

    fn preview_install(&self, pkg: &std::path::Path, pubkey: &std::path::Path) {
        match Self::verify_pkg(pkg, pubkey) {
            Ok((manifest, _, _)) => self.send(CoreEvent::InstallPreview {
                id: manifest.addon.id.clone(),
                version: manifest.addon.version.to_string(),
                network: manifest.permissions.network.clone(),
                storage_bytes: manifest.permissions.storage_bytes,
                secrets: manifest.permissions.secrets.clone(),
            }),
            Err(message) => self.fail("install", CoreError::Data(message)),
        }
    }

    fn confirm_install(&mut self, pkg: &std::path::Path, pubkey: &std::path::Path) {
        let (manifest, sig, key) = match Self::verify_pkg(pkg, pubkey) {
            Ok(parts) => parts,
            Err(message) => return self.fail("install", CoreError::Data(message)),
        };
        let exists = match self.core.db().get_addon(&manifest.addon.id) {
            Ok(rec) => rec.is_some(),
            Err(e) => return self.fail("install", e.into()),
        };
        let result = if exists {
            self.core
                .manager
                .update(pkg, &sig, &key, rvah_addon_host::InstallDecision::Approve)
        } else {
            self.core
                .manager
                .install(pkg, &sig, &key, rvah_addon_host::InstallDecision::Approve)
        };
        match result {
            Ok(installed) => {
                // Make the new add-on usable immediately.
                if let Some(factory) = &self.runtime_factory {
                    if let Ok(Some(rec)) = self.core.db().get_addon(&installed.id) {
                        let (runtime, host) = factory(&rec.id, &rec.capabilities);
                        self.core.register_runtime(rec.id, runtime, host);
                    }
                }
                self.send(CoreEvent::Installed {
                    id: installed.id,
                    version: installed.version,
                });
                self.load_home();
            }
            Err(e) => self.fail("install", CoreError::Data(e.to_string())),
        }
    }

    fn send_auth_state(&self, state: &DeviceCodeState) {
        let event = match state {
            DeviceCodeState::Pending {
                user_code,
                verification_url,
                ..
            } => CoreEvent::Auth {
                status: "pending".into(),
                user_code: Some(user_code.clone()),
                verification_url: Some(verification_url.clone()),
            },
            DeviceCodeState::Authorized => CoreEvent::Auth {
                status: "authorized".into(),
                user_code: None,
                verification_url: None,
            },
            DeviceCodeState::Expired => CoreEvent::Auth {
                status: "expired".into(),
                user_code: None,
                verification_url: None,
            },
            DeviceCodeState::Denied => CoreEvent::Auth {
                status: "denied".into(),
                user_code: None,
                verification_url: None,
            },
        };
        self.send(event);
    }

    fn load_home(&self) {
        let db = self.core.db();
        match (
            db.list_addons(),
            db.list_favorites(),
            db.recent_watch_states(10),
        ) {
            (Ok(addons), Ok(favorites), Ok(recents)) => self.send(CoreEvent::Home {
                addons,
                favorites,
                recents,
            }),
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => self.fail("home", e.into()),
        }
    }

    fn load_permissions(&self, addon_id: &str) {
        match self.core.db().get_permissions_json(addon_id) {
            Ok(granted_json) => self.send(CoreEvent::Permissions {
                addon_id: addon_id.to_string(),
                granted_json,
            }),
            Err(e) => self.fail("permissions", e.into()),
        }
    }

    fn load_settings(&self, addon_id: &str) {
        let rec = match self.core.db().get_addon(addon_id) {
            Ok(Some(rec)) => rec,
            Ok(None) => {
                return self.fail("settings", CoreError::AddonNotFound(addon_id.to_string()))
            }
            Err(e) => return self.fail("settings", e.into()),
        };
        let manifest_path = self
            .core
            .manager
            .install_dir(addon_id, &rec.version)
            .join("manifest.toml");
        let manifest = std::fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|text| Manifest::parse(&text).ok());
        let mut entries = Vec::new();
        if let Some(manifest) = manifest {
            let defaults = manifest.default_settings();
            for (key, spec) in &manifest.settings {
                let stored = self.core.db().get_setting(addon_id, key).ok().flatten();
                entries.push(SettingEntry {
                    key: key.clone(),
                    value: stored
                        .or_else(|| defaults.get(key).cloned())
                        .unwrap_or_default(),
                    value_type: spec.r#type.clone(),
                    options: spec.r#enum.clone().unwrap_or_default(),
                });
            }
        }
        self.send(CoreEvent::Settings {
            addon_id: addon_id.to_string(),
            entries,
        });
    }

    /// Diagnostics bundle export (FR-103, Phase 2 deliverable): JSON file with
    /// installed add-ons and recent events, pattern-scrubbed once more on the
    /// way out.
    fn export_diagnostics(&self, path: PathBuf) {
        let db = self.core.db();
        let (addons, events) = match (db.list_addons(), db.recent_events(200)) {
            (Ok(a), Ok(e)) => (a, e),
            (Err(e), _) | (_, Err(e)) => return self.fail("export", e.into()),
        };
        let redactor = Redactor::new();
        let bundle = serde_json::json!({
            "exported_at": unix_now(),
            "addons": addons.iter().map(|a| serde_json::json!({
                "id": a.id, "version": a.version, "status": a.status,
                "capabilities": a.capabilities,
            })).collect::<Vec<_>>(),
            "events": events.iter().map(|e| serde_json::json!({
                "level": e.level, "addon_id": e.addon_id, "code": e.code,
                "message": redactor.redact(&e.message),
            })).collect::<Vec<_>>(),
        });
        let result = serde_json::to_vec_pretty(&bundle)
            .map_err(|e| e.to_string())
            .and_then(|bytes| std::fs::write(&path, bytes).map_err(|e| e.to_string()));
        match result {
            Ok(()) => self.send(CoreEvent::Exported { path }),
            Err(e) => self.fail("export", CoreError::Data(e)),
        }
    }
}

/// The line for a companion stream that is starting, as the TV app words it.
fn companion_progress(status: &serde_json::Value) -> String {
    match status["stage"].as_str() {
        Some("tor") => format!(
            "Starting Tor… {} %",
            status["tor_progress"].as_u64().unwrap_or(0)
        ),
        Some("peers") => format!(
            "Finding peers · {} found",
            status["peers_found"].as_u64().unwrap_or(0)
        ),
        Some("metadata") => "Reading the file list…".to_owned(),
        _ => "Starting through Tor…".to_owned(),
    }
}

/// The sentence for a stream that died, as the TV app says it.
fn dead_sentence(reason: Option<&str>) -> &'static str {
    match reason {
        Some("no_peers") => "No peers for this release",
        Some("no_metadata") => "The release's file list could not be fetched",
        Some("no_video") => "This release has no video file",
        _ => "The stream stopped",
    }
}

impl<B: PlayerBackend + Send + 'static> CoreService<B> {
    /// The first enabled add-on that declares `capability`.
    fn enabled_with(&self, capability: &str) -> Option<String> {
        self.core
            .db()
            .list_addons()
            .ok()?
            .into_iter()
            .find_map(|addon| {
                (addon.status == rvah_data::AddonStatus::Enabled
                    && addon.capabilities.iter().any(|c| c == capability))
                .then_some(addon.id)
            })
    }

    /// A title was chosen. With a sources add-on and a debrid add-on its
    /// releases are looked for; a title of the debrid add-on's own, and
    /// any title without those add-ons, plays as it always did.
    fn open_title(&mut self, addon_id: String, item_id: String, title: String) {
        // An add-on that plays its own titles needs no sources for them.
        // (One the app does not know is asked, as before.)
        let installed = self.core.db().list_addons().unwrap_or_default();
        let plays_its_own = installed.iter().find(|a| a.id == addon_id).is_none_or(|a| {
            a.capabilities
                .iter()
                .any(|c| c == "resolve" || c == "debrid")
        });
        let (sources_id, debrid_id) =
            match (self.enabled_with("sources"), self.enabled_with("debrid")) {
                _ if plays_its_own => return self.handle(CoreRequest::Play { addon_id, item_id }),
                (Some(sources), Some(debrid)) => (sources, debrid),
                // Its own add-on cannot play it, and nothing else is there
                // to: say which add-on is missing. Asking the title's
                // add-on would only say that it may not.
                (sources, _) => {
                    let wanted = if sources.is_none() {
                        "sources"
                    } else {
                        "debrid"
                    };
                    return self.fail(
                        "play",
                        CoreError::Unavailable {
                            reason: missing_addon(&installed, wanted),
                            refused: false,
                        },
                    );
                }
            };
        // What to look for comes from the add-on's own details of the title;
        // a title without them is looked for by its name.
        let details = self.core.details(&addon_id, &item_id).ok();
        let (request, heading, runtime_secs) = match &details {
            Some(details) => {
                let item = &details.item;
                let episode = item.season.is_some() && item.episode.is_some();
                let request = SourceRequest {
                    kind: if episode {
                        SourceKind::Episode
                    } else {
                        SourceKind::Movie
                    },
                    imdb_id: item.provider_ids.get("imdb").cloned(),
                    title: details
                        .series_title
                        .clone()
                        .unwrap_or_else(|| item.title.clone()),
                    year: item.year.filter(|_| !episode),
                    season: item.season.filter(|_| episode),
                    episode: item.episode.filter(|_| episode),
                };
                let heading = sources::sources_title(
                    &item.title,
                    details.series_title.as_deref(),
                    item.season,
                    item.episode,
                );
                (request, heading, item.runtime_secs)
            }
            // Nothing to look for it by: it plays as it always did.
            None if title.is_empty() => {
                return self.handle(CoreRequest::Play { addon_id, item_id })
            }
            None => (
                SourceRequest {
                    kind: SourceKind::Movie,
                    imdb_id: None,
                    title: title.clone(),
                    year: None,
                    season: None,
                    episode: None,
                },
                title,
                None,
            ),
        };
        self.searches += 1;
        let search = self.searches;
        self.sources = Some(SourcesSession {
            search,
            // Only ordering: a list without it is still a list.
            refused: self.core.refused_releases(&debrid_id).unwrap_or_default(),
            debrid_id,
            title: (addon_id, item_id),
            heading,
            season: request.season,
            episode: request.episode,
            runtime_secs,
            releases: Vec::new(),
            tried: HashMap::new(),
            searching: true,
            note: None,
        });
        self.show_sources();
        // The companion and its Tor start while the list is read, when the
        // releases will be played through it.
        if let (Some(companion), Some(session)) = (&self.companion, &self.sources) {
            if self.core.addon_declares_companion(&session.debrid_id) {
                let companion = Arc::clone(companion);
                std::thread::spawn(move || {
                    let _ = companion.call("warm", "");
                });
            }
        }
        // The search runs on a thread of its own: it takes up to three
        // quarters of a minute, and the app stays usable meanwhile.
        let (found, requests) = (self.found.clone(), self.requests.clone());
        let sink: ReleasesSink = Arc::new(move |releases| {
            found.lock().unwrap_or_else(|e| e.into_inner()).partial = Some((search, releases));
            let _ = requests.send(CoreRequest::SourcesProgress);
        });
        match self.core.begin_sources(&sources_id, request, Some(sink)) {
            Ok(call) => {
                let (found, requests) = (self.found.clone(), self.requests.clone());
                std::thread::spawn(move || {
                    let done = call.run();
                    found.lock().unwrap_or_else(|e| e.into_inner()).done = Some((search, done));
                    let _ = requests.send(CoreRequest::SourcesProgress);
                });
            }
            Err(e) => {
                if let Some(session) = &mut self.sources {
                    session.searching = false;
                    session.note = Some(e.to_string());
                }
                self.show_sources();
            }
        }
    }

    /// The search has releases to show, or has ended.
    fn sources_progress(&mut self) {
        let (partial, done) = {
            let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
            (found.partial.take(), found.done.take())
        };
        let current = self.sources.as_ref().map(|s| s.search);
        if let Some((search, releases)) = partial {
            if let Some(session) = self
                .sources
                .as_mut()
                .filter(|s| s.search == search && s.searching)
            {
                session.releases = releases;
            }
        }
        if let Some((search, done)) = done {
            // Settled whoever still looks: the add-on's standing depends on it.
            let result = self.core.finish_sources(done);
            if let Some(session) = self.sources.as_mut().filter(|s| s.search == search) {
                session.searching = false;
                match result {
                    Ok(releases) => session.releases = releases,
                    // What was found before it ended stays listed.
                    Err(_) if !session.releases.is_empty() => {
                        session.note =
                            Some("The search ended early: not every place answered in time".into())
                    }
                    Err(e) => session.note = Some(e.to_string()),
                }
            }
        }
        if current.is_some() {
            self.show_sources();
        }
    }

    fn show_sources(&self) {
        let Some(session) = &self.sources else {
            return;
        };
        let rows = sources::listed(session.releases.clone(), &session.refused)
            .into_iter()
            .map(|release| ReleaseRow {
                line: sources::release_line(&release),
                note: session.tried.get(&release.info_hash).cloned().or_else(|| {
                    session
                        .refused
                        .get(&release.info_hash)
                        .map(|why| format!("Refused before: {why}"))
                }),
                info_hash: release.info_hash,
                name: release.name,
            })
            .collect();
        self.send(CoreEvent::Sources {
            title: session.heading.clone(),
            rows,
            searching: session.searching,
            note: session.note.clone(),
        });
    }

    /// Play the release chosen, or the next one that will play.
    /// Whether the Sources screen was left since the choice being tried
    /// was made: nobody waits for its outcome any more.
    fn left(&self) -> bool {
        self.leaves.load(Ordering::SeqCst) != self.chosen_under
    }

    /// Play the release chosen, or the next one that will play. `leave` is
    /// the count of leaves the choice was made under.
    fn play_release(&mut self, info_hash: &str, leave: u64) {
        self.chosen_under = leave;
        // A choice from before the screen was left, read only now because
        // this thread was busy: nobody is there for it.
        if self.left() {
            return;
        }
        let Some(session) = &mut self.sources else {
            return;
        };
        session.note = None;
        let listed = sources::listed(session.releases.clone(), &session.refused);
        let Some(pick) = listed.iter().find(|r| r.info_hash == info_hash).cloned() else {
            session.note = Some("That release is no longer listed".into());
            return self.show_sources();
        };
        let candidates = sources::candidates(&listed, &pick, &session.tried, &session.refused);
        // Whatever plays makes way, and with it its stream.
        self.leave_stream();
        let began = Instant::now();
        // A companion that was only just started has no Tor yet: asked for a
        // release now, it would turn every one down for its own reason.
        let through_companion = self.companion.is_some()
            && self
                .sources
                .as_ref()
                .is_some_and(|s| self.core.addon_declares_companion(&s.debrid_id));
        let ready = if through_companion {
            self.await_tor()
        } else {
            Ok(())
        };
        let outcome = ready.and_then(|()| {
            sources::first_playable(
                &mut ReleaseTries {
                    service: self,
                    began,
                },
                &candidates,
            )
        });
        match outcome {
            // Left while the last step was taken: nothing is started for
            // nobody, and nothing is shown: a list sent now would take the
            // place of whatever they went on to.
            Ok((_, prepared)) if self.left() => {
                let _ = self.core.stop_playback(prepared.session_id);
                self.leave_stream();
            }
            Ok((_, prepared)) => self.start_prepared(prepared),
            Err(_) if self.left() => {}
            Err(ended) => {
                if let Some(session) = &mut self.sources {
                    let (TryError::Unavailable(why) | TryError::Busy(why) | TryError::Ended(why)) =
                        ended;
                    session.note = Some(why);
                }
                self.show_sources();
            }
        }
    }

    /// Hand a prepared playback to the player.
    fn start_prepared(&mut self, prepared: PreparedPlayback) {
        if let Err(e) = self.core.start_prepared_playback(&prepared) {
            self.leave_stream();
            return self.fail("play", e);
        }
        if let Err(e) = self.core.player.play() {
            self.leave_stream();
            return self.fail("play", CoreError::Player(e));
        }
        let (addon_id, item_id) = self
            .sources
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_default();
        self.send(CoreEvent::PlaybackStarted {
            session_id: prepared.session_id.0,
            addon_id,
            item_id,
            url: prepared.source.url.clone(),
            subtitles: prepared
                .source
                .subtitles
                .iter()
                .map(|t| t.label.clone().unwrap_or_else(|| t.lang.clone()))
                .collect(),
        });
        self.send(CoreEvent::Playback(self.snapshot()));
    }

    /// One call to the companion, read as JSON.
    fn ask_companion(&self, method: &str, arg: &str) -> Result<serde_json::Value, TryError> {
        let companion = self
            .companion
            .as_ref()
            .ok_or_else(|| TryError::Ended(COMPANION_MISSING.into()))?;
        match companion.call(method, arg) {
            Ok(answer) => {
                serde_json::from_str(&answer).map_err(|_| TryError::Ended(COMPANION_SILENT.into()))
            }
            Err(CompanionError::Missing) => Err(TryError::Ended(COMPANION_MISSING.into())),
            Err(CompanionError::Failed(_)) => Err(TryError::Ended(COMPANION_SILENT.into())),
        }
    }

    /// Stop the companion stream that plays, if one does.
    fn leave_stream(&mut self) {
        if let (Some(stream), Some(companion)) = (self.stream.take(), &self.companion) {
            let _ = companion.call("stop", &stream);
        }
    }

    /// While a companion stream plays, read what it is doing about once a
    /// second and pass it on. A companion that gives no answer is not
    /// asked again for this stream: every call would hold this thread for
    /// seconds, with the player's own requests queued behind it.
    fn stream_details(&mut self) {
        let Some(stream) = self.stream.clone() else {
            return;
        };
        if !self.details_answered || self.details_asked.elapsed() < DETAILS_EVERY {
            return;
        }
        self.details_asked = Instant::now();
        let lines = match self.ask_companion("panel", &stream) {
            Ok(answer) => match answer["lines"].as_array() {
                Some(lines) => lines
                    .iter()
                    .filter_map(|l| l.as_str().map(str::to_owned))
                    .collect(),
                None => {
                    self.details_answered = false;
                    vec!["Stream   the companion no longer has this stream".to_owned()]
                }
            },
            Err(_) => {
                self.details_answered = false;
                vec!["Stream   no answer from the companion".to_owned()]
            }
        };
        self.send(CoreEvent::StreamDetails { lines });
    }

    /// Wait until the companion's Tor carries traffic, saying how far its
    /// start has come.
    fn await_tor(&mut self) -> Result<(), TryError> {
        let began = Instant::now();
        loop {
            if self.left() {
                return Err(TryError::Ended("the player was left".into()));
            }
            let tor = self.ask_companion("warm", "")?;
            if tor["ready"] == true {
                return Ok(());
            }
            self.send(CoreEvent::Preparing {
                line: format!("Starting Tor… {} %", tor["progress"].as_u64().unwrap_or(0)),
            });
            if began.elapsed() >= COMPANION_START_LIMIT {
                return Err(TryError::Ended(
                    "Tor did not connect within a minute".into(),
                ));
            }
            std::thread::sleep(COMPANION_POLL);
        }
    }

    /// Wait until the stream `id` can be opened (its status names the
    /// file), and say where a player reads it.
    fn await_stream(&mut self, id: &str) -> Result<String, TryError> {
        let began = Instant::now();
        loop {
            if self.left() {
                return Err(TryError::Ended("the player was left".into()));
            }
            let status = self.ask_companion("status", id)?;
            if status.get("error").is_some() {
                return Err(TryError::Unavailable("The stream stopped".into()));
            }
            if status["state"] == "dead" {
                return Err(TryError::Unavailable(
                    dead_sentence(status["dead_reason"].as_str()).into(),
                ));
            }
            if !status["file_bytes"].is_null() {
                break;
            }
            let stage = status["stage"].as_str();
            self.send(CoreEvent::Preparing {
                line: companion_progress(&status),
            });
            if began.elapsed() >= COMPANION_START_LIMIT {
                return Err(match stage {
                    // The next release would wait for the same Tor.
                    Some("tor") => TryError::Ended("Tor did not connect within a minute".into()),
                    _ => TryError::Unavailable("This release did not start within a minute".into()),
                });
            }
            std::thread::sleep(COMPANION_POLL);
        }
        let address = self.ask_companion("address", id)?;
        address["url"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| TryError::Unavailable("The stream stopped".into()))
    }
}

/// The sentence for a title nothing can play: no add-on with `capability`
/// is enabled. One that is installed and switched off, or was quarantined
/// after failing, is named, with where to switch it on.
fn missing_addon(installed: &[rvah_data::AddonRecord], capability: &str) -> String {
    let off = installed
        .iter()
        .filter(|addon| addon.capabilities.iter().any(|c| c == capability))
        .map(|addon| {
            let state = match addon.status {
                rvah_data::AddonStatus::Quarantined => "was quarantined after failing",
                _ => "is disabled",
            };
            format!("{} {state}", addon.id)
        })
        .collect::<Vec<_>>();
    if off.is_empty() {
        format!("No {capability} add-on is installed, and this title's add-on cannot play it")
    } else {
        format!(
            "No {capability} add-on is enabled: {}. Enable it on Home",
            off.join(", ")
        )
    }
}

/// The tries of one choice, made with the service's core and companion.
struct ReleaseTries<'a, B: PlayerBackend> {
    service: &'a mut CoreService<B>,
    began: Instant,
}

impl<B: PlayerBackend + Send + 'static> Tries for ReleaseTries<'_, B> {
    type Prepared = PreparedPlayback;

    fn prepare(&mut self, release: &Release) -> Result<PreparedPlayback, TryError> {
        let service = &mut *self.service;
        let Some(session) = &service.sources else {
            return Err(TryError::Ended("the player was left".into()));
        };
        let (debrid_id, title) = (session.debrid_id.clone(), session.title.clone());
        let (season, episode, runtime_secs) =
            (session.season, session.episode, session.runtime_secs);
        // The companion runs one stream, and this app is its only host:
        // anything it still runs has nobody watching it.
        if service.companion.is_some() {
            if let Ok(list) = service.ask_companion("list", "") {
                for stream in list["streams"].as_array().into_iter().flatten() {
                    if let (Some(id), Some(companion)) =
                        (stream["stream_id"].as_str(), &service.companion)
                    {
                        let _ = companion.call("stop", id);
                    }
                }
            }
        }
        let watched = service.companion.clone();
        // What an earlier call left is not this one's.
        if let Some(watched) = &watched {
            watched.take_trouble();
        }
        let capabilities = PlaybackCapabilities::desktop(
            service.core.player.backend(),
            service.companion.is_some(),
        );
        let mut prepared = service
            .core
            .prepare_release(
                &debrid_id,
                release,
                season,
                episode,
                runtime_secs,
                (&title.0, &title.1),
                capabilities,
            )
            .map_err(|e| {
                // The companion would not take the stream for a reason of
                // its own (no Tor, low storage, busy, gone): no other
                // release would have done better, whatever the add-on made
                // of it. The choice ends, and no release is marked.
                if let Some(trouble) = watched.as_ref().and_then(|w| w.take_trouble()) {
                    return TryError::Ended(trouble);
                }
                match e {
                    CoreError::Unavailable { reason, .. } => TryError::Unavailable(reason),
                    CoreError::Provider(e) if e.code == AddonErrorCode::Quota => {
                        TryError::Busy(e.message)
                    }
                    other => TryError::Ended(other.to_string()),
                }
            })?;
        if prepared.source.protocol != Protocol::Companion {
            return Ok(prepared);
        }
        let Some(id) = Protocol::companion_stream_id(&prepared.source.url).map(str::to_owned)
        else {
            let _ = service.core.stop_playback(prepared.session_id);
            return Err(TryError::Unavailable("The stream stopped".into()));
        };
        match service.await_stream(&id) {
            Ok(address) => {
                // The player reads where the companion serves the stream.
                prepared.source.url = address;
                service.stream = Some(id);
                service.details_asked = Instant::now() - DETAILS_EVERY;
                service.details_answered = true;
                Ok(prepared)
            }
            Err(e) => {
                // No playback comes of it: neither its session nor its
                // stream has anybody left.
                let _ = service.core.stop_playback(prepared.session_id);
                if let Some(companion) = &service.companion {
                    let _ = companion.call("stop", &id);
                }
                Err(e)
            }
        }
    }

    fn failed(&mut self, release: &Release, reason: &str) {
        if let Some(session) = &mut self.service.sources {
            session
                .tried
                .insert(release.info_hash.clone(), reason.to_owned());
        }
        self.service.show_sources();
    }

    fn progress(&mut self, line: &str) {
        self.service.send(CoreEvent::Preparing {
            line: line.to_owned(),
        });
    }

    fn wanted(&self) -> bool {
        !self.service.left()
    }

    fn now(&self) -> Duration {
        self.began.elapsed()
    }

    fn pause(&mut self, time: Duration) {
        // In steps, so that leaving ends the wait.
        let until = Instant::now() + time;
        while Instant::now() < until && self.wanted() {
            std::thread::sleep(Duration::from_millis(50).min(until - Instant::now()));
        }
    }
}
