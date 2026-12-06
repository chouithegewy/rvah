//! End-to-end UI-service flows over a real core (fixture add-on, MockPlayer):
//! intents → CoreService thread → events → reducers.

use std::sync::Arc;
use std::time::Duration;

use rvah_addon_host::{AddonManager, Capability, InProcessRuntime, InstallDecision};
use rvah_auth::{MemoryVault, SecretVault};
use rvah_core::AppCore;
use rvah_data::Database;
use rvah_player::PlayerState;
use rvah_testkit::{
    write_fixture_package, write_fixture_package_with_secrets, CatalogEchoProvider,
    DeviceAuthProvider, MockPlayer, NoopHost, ECHO_FIXTURE_ID,
};
use rvah_ui::{intent, reduce, CoreHandle, CoreService, Load, Screen, UiIntent, UiState};

struct World {
    _tmp: tempfile::TempDir,
    handle: CoreHandle,
    state: UiState,
}

const LINK_ID: &str = "com.rvah.fixtures.link";

impl World {
    fn new() -> Self {
        Self::build(false)
    }

    /// Also installs an add-on that signs in by device code, approving on
    /// the second poll.
    fn with_link_addon() -> Self {
        Self::build(true)
    }

    fn build(link_addon: bool) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open_in_memory().unwrap());
        let manager = AddonManager::new(Arc::clone(&db), tmp.path().join("addons"));
        let (pkg, sig, pubkey) = write_fixture_package(tmp.path());
        manager
            .install(&pkg, &sig, &pubkey, InstallDecision::Approve)
            .unwrap();
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let mut core = AppCore::new(manager, db, vault, MockPlayer::new());
        core.register_runtime(
            ECHO_FIXTURE_ID,
            Box::new(InProcessRuntime::new(
                Arc::new(CatalogEchoProvider),
                vec![Capability::Catalog, Capability::Search, Capability::Resolve],
            )),
            Arc::new(NoopHost::default()),
        );
        if link_addon {
            let (pkg, sig, pubkey) = write_fixture_package_with_secrets(
                tmp.path(),
                LINK_ID,
                &["catalog", "auth"],
                &["api_token"],
            );
            core.manager
                .install(&pkg, &sig, &pubkey, InstallDecision::Approve)
                .unwrap();
            core.register_runtime(
                LINK_ID,
                Box::new(InProcessRuntime::new(
                    Arc::new(DeviceAuthProvider::new(2, &[("api_token", "tok-1")])),
                    vec![Capability::Catalog, Capability::Auth],
                )),
                Arc::new(NoopHost::default()),
            );
        }
        // Same factory shape rvah-app uses: fresh installs get the simulator
        // runtime immediately.
        let factory: rvah_ui::RuntimeFactory = Box::new(|_id, caps| {
            let caps = caps
                .iter()
                .filter_map(|c| match c.as_str() {
                    "catalog" => Some(Capability::Catalog),
                    "search" => Some(Capability::Search),
                    "resolve" => Some(Capability::Resolve),
                    _ => None,
                })
                .collect();
            (
                Box::new(InProcessRuntime::new(Arc::new(CatalogEchoProvider), caps))
                    as Box<dyn rvah_addon_host::AddonRuntime>,
                Arc::new(NoopHost::default()) as Arc<dyn rvah_addon_sdk::HostApi>,
            )
        });
        World {
            _tmp: tmp,
            handle: CoreService::spawn_with(core, Some(factory)),
            state: UiState::default(),
        }
    }

    fn send(&mut self, ui_intent: UiIntent) {
        if let Some(req) = intent(&mut self.state, ui_intent) {
            self.handle.requests.send(req).unwrap();
        }
    }

    /// Apply every event the core produces within the timeout.
    fn pump(&mut self) {
        let event = self
            .handle
            .events
            .recv_timeout(Duration::from_secs(2))
            .expect("no core event within timeout");
        reduce(&mut self.state, event);
        // Drain whatever arrived alongside it without waiting again.
        while let Ok(more) = self.handle.events.try_recv() {
            reduce(&mut self.state, more);
        }
    }

    /// Pump until `done` holds. A request may answer with several events
    /// sent back to back; `pump` alone can return between them.
    fn pump_until(&mut self, done: impl Fn(&UiState) -> bool) {
        while !done(&self.state) {
            self.pump();
        }
    }
}

#[test]
fn home_lists_installed_addon() {
    let mut w = World::new();
    w.send(UiIntent::OpenHome);
    w.pump();
    let Load::Loaded(home) = &w.state.home else {
        panic!("home not loaded: {:?}", w.state.home);
    };
    assert_eq!(home.addons.len(), 1);
    assert_eq!(home.addons[0].id, ECHO_FIXTURE_ID);
}

#[test]
fn browse_flow_loads_pages_and_history_works() {
    let mut w = World::new();
    w.send(UiIntent::OpenBrowse {
        addon_id: ECHO_FIXTURE_ID.into(),
        path: None,
    });
    w.pump();
    let Load::Loaded(page) = &w.state.browse else {
        panic!("browse not loaded");
    };
    assert_eq!(page.items.len(), 2);

    w.send(UiIntent::OpenBrowse {
        addon_id: ECHO_FIXTURE_ID.into(),
        path: Some("/movies".into()),
    });
    w.pump();
    w.send(UiIntent::NavBack);
    w.pump();
    assert_eq!(w.state.browse_loc.as_ref().unwrap().path, None);
    assert!(matches!(w.state.browse, Load::Loaded(_)));
}

#[test]
fn search_all_returns_normalized_results() {
    let mut w = World::new();
    w.send(UiIntent::OpenSearch { addon_id: None });
    w.send(UiIntent::SetSearchQuery("naruto".into()));
    w.send(UiIntent::SubmitSearch);
    w.pump();
    let Load::Loaded(results) = &w.state.search else {
        panic!("search not loaded");
    };
    assert_eq!(results.len(), 1);
    assert!(results[0].1.as_ref().unwrap().items.len() == 1);
}

#[test]
fn play_starts_session_and_playback_updates() {
    let mut w = World::new();
    w.send(UiIntent::PlayItem {
        addon_id: ECHO_FIXTURE_ID.into(),
        item_id: "m1".into(),
    });
    assert!(w.state.player.resolving);
    w.pump_until(|s| s.player.state.is_some());
    assert_eq!(w.state.screen, Screen::Player);
    assert!(!w.state.player.resolving);
    assert!(w
        .state
        .player
        .now_playing
        .as_deref()
        .unwrap()
        .contains("m1.mp4"));
    // The UI-level Play request starts playback instead of only loading paused.
    assert_eq!(w.state.player.state, Some(PlayerState::Buffering));
}

#[test]
fn permissions_revoke_and_regrant_roundtrip() {
    let mut w = World::new();
    w.send(UiIntent::OpenPermissions {
        addon_id: ECHO_FIXTURE_ID.into(),
    });
    w.pump();
    assert!(matches!(w.state.permissions, Load::Loaded(Some(_))));

    w.send(UiIntent::Revoke {
        addon_id: ECHO_FIXTURE_ID.into(),
    });
    w.pump();
    assert!(matches!(w.state.permissions, Load::Loaded(None)));

    w.send(UiIntent::Grant {
        addon_id: ECHO_FIXTURE_ID.into(),
    });
    w.pump();
    assert!(matches!(w.state.permissions, Load::Loaded(Some(_))));
}

#[test]
fn settings_load_from_manifest_schema() {
    let mut w = World::new();
    w.send(UiIntent::OpenSettings {
        addon_id: ECHO_FIXTURE_ID.into(),
    });
    w.pump();
    // Echo fixture manifest declares no settings — loaded but empty.
    assert_eq!(w.state.settings, Load::Loaded(vec![]));
}

#[test]
fn diagnostics_export_writes_redacted_bundle() {
    let mut w = World::new();
    let path = w._tmp.path().join("bundle.json");
    w.send(UiIntent::OpenDiagnostics);
    w.pump();
    w.send(UiIntent::ExportDiagnostics { path: path.clone() });
    w.pump();
    assert!(w
        .state
        .export_status
        .as_deref()
        .unwrap()
        .contains("exported"));
    let bundle: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(bundle["addons"][0]["id"], ECHO_FIXTURE_ID);
    assert!(bundle["events"].is_array());
}

/// Package a fixture add-on and write hex pubkey + sig files, GUI-style.
fn packaged_addon(dir: &std::path::Path, id: &str) -> (String, String) {
    let (pkg, sig, pubkey) = rvah_testkit::write_named_fixture_package(dir, id, &["catalog"]);
    let sig_path = format!("{}.sig", pkg.display());
    std::fs::write(&sig_path, hex::encode(sig)).unwrap();
    let pub_path = dir.join(format!("{id}.pub"));
    std::fs::write(&pub_path, hex::encode(pubkey.to_bytes())).unwrap();
    (
        pkg.to_str().unwrap().to_string(),
        pub_path.to_str().unwrap().to_string(),
    )
}

#[test]
fn gui_install_preview_approve_flow() {
    let mut w = World::new();
    let (pkg, pubkey) = packaged_addon(w._tmp.path(), "com.example.guiinstall");

    w.send(UiIntent::OpenInstall);
    w.send(UiIntent::SetInstallPkg(pkg));
    w.send(UiIntent::SetInstallPubkey(pubkey));
    w.send(UiIntent::PreviewInstall);
    w.pump();
    let Load::Loaded(preview) = &w.state.install else {
        panic!("preview not loaded: {:?}", w.state.install);
    };
    assert_eq!(preview.id, "com.example.guiinstall");
    assert_eq!(preview.storage_bytes, 1024 * 1024);

    w.send(UiIntent::ConfirmInstall);
    // Confirm emits Installed then a refreshed Home; pump until both landed.
    w.pump();
    if !matches!(w.state.home, Load::Loaded(_)) {
        w.pump();
    }
    assert_eq!(w.state.screen, Screen::Home);
    assert!(w
        .state
        .install_done
        .as_deref()
        .unwrap()
        .contains("guiinstall"));
    let Load::Loaded(home) = &w.state.home else {
        panic!("home not refreshed");
    };
    assert!(home.addons.iter().any(|a| a.id == "com.example.guiinstall"));

    // The factory registered a runtime: the new add-on browses immediately.
    w.send(UiIntent::OpenBrowse {
        addon_id: "com.example.guiinstall".into(),
        path: None,
    });
    w.pump();
    assert!(matches!(w.state.browse, Load::Loaded(_)));
}

#[test]
fn gui_install_rejects_tampered_package() {
    let mut w = World::new();
    let (pkg, pubkey) = packaged_addon(w._tmp.path(), "com.example.tamperedgui");
    let mut bytes = std::fs::read(&pkg).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    std::fs::write(&pkg, bytes).unwrap();

    w.send(UiIntent::OpenInstall);
    w.send(UiIntent::SetInstallPkg(pkg));
    w.send(UiIntent::SetInstallPubkey(pubkey));
    w.send(UiIntent::PreviewInstall);
    w.pump();
    let Load::Failed(error) = &w.state.install else {
        panic!("expected failed install, got {:?}", w.state.install);
    };
    assert!(error.message.contains("signature"));
    // Approve without a verified preview is refused client-side too.
    assert_eq!(
        rvah_ui::intent(&mut w.state, UiIntent::ConfirmInstall),
        None
    );
}

#[test]
fn auth_flow_reaches_authorized_via_polling() {
    let mut w = World::with_link_addon();
    w.send(UiIntent::OpenAuth {
        addon_id: LINK_ID.into(),
    });
    w.pump();
    let Load::Loaded(auth) = &w.state.auth else {
        panic!("auth not loaded: {:?}", w.state.auth);
    };
    assert_eq!(auth.status, "pending");
    assert_eq!(auth.user_code.as_deref(), Some("WXYZ-1234"));
    assert_eq!(
        auth.verification_url.as_deref(),
        Some("https://example.com/device")
    );

    for _ in 0..2 {
        w.send(UiIntent::PollAuth);
        w.pump();
    }
    let Load::Loaded(auth) = &w.state.auth else {
        panic!("auth not loaded: {:?}", w.state.auth);
    };
    assert_eq!(auth.status, "authorized");
}

#[test]
fn sign_in_for_an_add_on_without_auth_fails_visibly() {
    let mut w = World::new();
    w.send(UiIntent::OpenAuth {
        addon_id: ECHO_FIXTURE_ID.into(),
    });
    w.pump();
    assert!(
        matches!(&w.state.auth, Load::Failed(_)),
        "{:?}",
        w.state.auth
    );
}

// ---- From a title to a companion stream that plays (the desktop's Sources flow) ----

mod companion_flow {
    use super::*;
    use rvah_addon_host::{Companion, CompanionError};
    use rvah_addon_sdk::{Protocol, Release, ResolveResult};
    use rvah_testkit::{
        mp4_source, write_companion_fixture_package, write_named_fixture_package, DebridProvider,
        StaticSourcesProvider,
    };
    use rvah_ui::{CoreEvent, CoreRequest, PlayerCommand};
    use std::sync::Mutex;

    /// A catalogue of titles that plays nothing itself, as a discovery add-on is.
    const TITLES_ID: &str = "com.rvah.fixtures.titles";
    const SOURCES_ID: &str = "com.rvah.fixtures.sources";
    const DEBRID_ID: &str = "com.rvah.fixtures.tor";
    const STREAM: &str = "0123456789abcdef";
    const ADDRESS: &str = "http://127.0.0.1:9/token/stream/0123456789abcdef";

    /// A companion whose stream names its file at the second look.
    #[derive(Default)]
    struct FakeCompanion {
        calls: Mutex<Vec<(String, String)>>,
    }
    impl FakeCompanion {
        fn asked(&self, method: &str) -> usize {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == method)
                .count()
        }
    }
    impl Companion for FakeCompanion {
        fn call(&self, method: &str, arg: &str) -> Result<String, CompanionError> {
            let looks = self.asked("status");
            let warmed = self.asked("warm");
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), arg.to_string()));
            Ok(match method {
                // Tor is still starting at the first two looks: the one the app takes
                // when the list opens, and the first one of a choice.
                "warm" if warmed < 2 => r#"{"ready":false,"progress":44,"blocked":null}"#.into(),
                "warm" => r#"{"ready":true,"progress":100,"blocked":null}"#.into(),
                "status" if looks == 0 => {
                    r#"{"state":"starting","stage":"peers","peers_found":2,"file_bytes":null}"#
                        .into()
                }
                "status" => r#"{"state":"starting","stage":"buffering","file_bytes":1000}"#.into(),
                "address" => format!(r#"{{"url":"{ADDRESS}"}}"#),
                "list" => r#"{"streams":[]}"#.into(),
                "panel" => r#"{"lines":["Start    file known after 1 s"]}"#.into(),
                _ => "{}".into(),
            })
        }
    }

    fn release(hash: &str, name: &str) -> Release {
        Release {
            name: name.into(),
            info_hash: hash.repeat(40),
            size_bytes: Some(2_000_000_000),
            seeders: Some(12),
            origin: Some("Example".into()),
            trackers: vec![],
        }
    }

    struct Flow {
        _tmp: tempfile::TempDir,
        handle: CoreHandle,
        companion: Arc<FakeCompanion>,
        debrid: Arc<DebridProvider>,
    }

    fn flow() -> Flow {
        let tmp = tempfile::tempdir().unwrap();
        let db = Arc::new(Database::open_in_memory().unwrap());
        let manager = AddonManager::new(Arc::clone(&db), tmp.path().join("addons"));
        let install = |(pkg, sig, pubkey): (std::path::PathBuf, [u8; 64], _)| {
            manager
                .install(&pkg, &sig, &pubkey, InstallDecision::Approve)
                .unwrap();
        };
        install(write_fixture_package(tmp.path()));
        install(write_named_fixture_package(
            tmp.path(),
            TITLES_ID,
            &["catalog"],
        ));
        install(write_named_fixture_package(
            tmp.path(),
            SOURCES_ID,
            &["sources"],
        ));
        install(write_companion_fixture_package(
            tmp.path(),
            DEBRID_ID,
            &["debrid"],
        ));
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let mut core = AppCore::new(manager, db, vault, MockPlayer::new());
        core.register_runtime(
            ECHO_FIXTURE_ID,
            Box::new(InProcessRuntime::new(
                Arc::new(CatalogEchoProvider),
                vec![Capability::Catalog, Capability::Search, Capability::Resolve],
            )),
            Arc::new(NoopHost::default()),
        );
        core.register_runtime(
            TITLES_ID,
            Box::new(InProcessRuntime::new(
                Arc::new(CatalogEchoProvider),
                vec![Capability::Catalog],
            )),
            Arc::new(NoopHost::default()),
        );
        core.register_runtime(
            SOURCES_ID,
            Box::new(InProcessRuntime::new(
                Arc::new(StaticSourcesProvider {
                    releases: vec![
                        release("a", "Film.2160p"),
                        release("b", "Film.1080p"),
                        release("c", "Film.720p"),
                    ],
                    delay: Duration::from_millis(50),
                }),
                vec![Capability::Sources],
            )),
            Arc::new(NoopHost::default()),
        );
        let mut stream = mp4_source(&Protocol::companion_reference(STREAM).unwrap());
        stream.protocol = Protocol::Companion;
        let debrid = Arc::new(DebridProvider::new(ResolveResult::Playables(vec![stream])));
        core.register_runtime(
            DEBRID_ID,
            Box::new(InProcessRuntime::new(
                debrid.clone(),
                vec![Capability::Debrid],
            )),
            Arc::new(NoopHost::default()),
        );
        let companion = Arc::new(FakeCompanion::default());
        Flow {
            _tmp: tmp,
            handle: CoreService::spawn_full(core, None, Some(companion.clone())),
            companion,
            debrid,
        }
    }

    impl Flow {
        fn next(&self) -> CoreEvent {
            self.handle
                .events
                .recv_timeout(Duration::from_secs(10))
                .expect("an event")
        }
        /// The next event `wanted` picks out, passing over the others.
        fn until<T>(&self, wanted: impl Fn(CoreEvent) -> Option<T>) -> T {
            loop {
                if let Some(found) = wanted(self.next()) {
                    return found;
                }
            }
        }
    }

    #[test]
    fn a_title_lists_its_releases_and_a_chosen_one_plays_from_the_companions_address() {
        let f = flow();
        f.handle
            .requests
            .send(CoreRequest::OpenTitle {
                addon_id: TITLES_ID.into(),
                item_id: "m1".into(),
                title: "A Film".into(),
            })
            .unwrap();
        // The screen opens at once, searching; the list comes when found.
        let (title, rows) = f.until(|e| match e {
            CoreEvent::Sources {
                title,
                rows,
                searching: false,
                ..
            } => Some((title, rows)),
            _ => None,
        });
        assert_eq!(title, "A Film");
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["Film.2160p", "Film.1080p", "Film.720p"]
        );
        assert_eq!(rows[0].line, "2160p · 2.0 GB · 12 seeders · Example");

        f.handle
            .requests
            .send(CoreRequest::PlayRelease {
                info_hash: "b".repeat(40),
            })
            .unwrap();
        // A companion that was only just started has no Tor yet: that is
        // waited for before any release is asked of it, or every release
        // would fail for the companion's own reason.
        let line = f.until(|e| match e {
            CoreEvent::Preparing { line } => Some(line),
            _ => None,
        });
        assert_eq!(line, "Starting Tor… 44 %");
        let line = f.until(|e| match e {
            CoreEvent::Preparing { line } if line.starts_with("Finding") => Some(line),
            _ => None,
        });
        assert_eq!(line, "Finding peers · 2 found");
        let url = f.until(|e| match e {
            CoreEvent::PlaybackStarted { url, .. } => Some(url),
            _ => None,
        });
        // The player is given where the companion serves the stream, not the add-on's reference to it.
        assert_eq!(url, ADDRESS);
        assert_eq!(f.debrid.seen.lock().unwrap()[0].0.info_hash, "b".repeat(40));
        assert!(f.companion.asked("status") >= 2);
        assert_eq!(f.companion.asked("address"), 1);

        // Its details are read while it plays, about once a second of ticks.
        for _ in 0..4 {
            f.handle.requests.send(CoreRequest::TickPlayback).unwrap();
        }
        let lines = f.until(|e| match e {
            CoreEvent::StreamDetails { lines } => Some(lines),
            _ => None,
        });
        assert_eq!(lines, ["Start    file known after 1 s"]);

        // Stopped, the stream is stopped at the companion too.
        f.handle
            .requests
            .send(CoreRequest::Player(PlayerCommand::Stop))
            .unwrap();
        f.until(|e| matches!(e, CoreEvent::Playback(_)).then_some(()));
        assert_eq!(
            f.companion
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(m, a)| m == "stop" && a == STREAM)
                .count(),
            1
        );
    }

    #[test]
    fn a_title_of_an_add_on_that_plays_its_own_goes_straight_to_the_player() {
        let f = flow();
        // The fixture catalogue resolves its own titles: no sources are looked for.
        f.handle
            .requests
            .send(CoreRequest::OpenTitle {
                addon_id: ECHO_FIXTURE_ID.into(),
                item_id: "m1".into(),
                title: "X".into(),
            })
            .unwrap();
        let first = f.next();
        assert!(
            matches!(first, CoreEvent::PlaybackStarted { .. }),
            "{first:?}"
        );
        // Nor for a title of the debrid add-on's own.
        f.handle
            .requests
            .send(CoreRequest::OpenTitle {
                addon_id: DEBRID_ID.into(),
                item_id: "x".into(),
                title: "X".into(),
            })
            .unwrap();
        let next = f.until(|e| (!matches!(e, CoreEvent::Playback(_))).then_some(e));
        assert!(!matches!(next, CoreEvent::Sources { .. }), "{next:?}");
    }
}
