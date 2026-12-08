//! The service ends with its handle, and the player with the service: a
//! program that ends right after must leave no player process behind.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use rvah_addon_host::AddonManager;
use rvah_addon_sdk::PlayableSource;
use rvah_auth::{MemoryVault, SecretVault};
use rvah_core::AppCore;
use rvah_data::Database;
use rvah_player::{PlayerBackend, PlayerError, PlayerEvent};
use rvah_testkit::MockPlayer;
use rvah_ui::CoreService;

/// A player that says when it is gone, a little after it is let go of (as
/// a player process takes a moment to be ended and waited for).
struct Marked {
    inner: MockPlayer,
    gone: Arc<AtomicBool>,
}

impl Drop for Marked {
    fn drop(&mut self) {
        std::thread::sleep(Duration::from_millis(60));
        self.gone.store(true, Ordering::SeqCst);
    }
}

impl PlayerBackend for Marked {
    fn load(&mut self, source: &PlayableSource, start_at: f64) -> Result<(), PlayerError> {
        self.inner.load(source, start_at)
    }
    fn play(&mut self) -> Result<(), PlayerError> {
        self.inner.play()
    }
    fn pause(&mut self) -> Result<(), PlayerError> {
        self.inner.pause()
    }
    fn stop(&mut self) -> Result<(), PlayerError> {
        self.inner.stop()
    }
    fn seek(&mut self, secs: f64) -> Result<(), PlayerError> {
        self.inner.seek(secs)
    }
    fn set_volume(&mut self, volume: f32) -> Result<(), PlayerError> {
        self.inner.set_volume(volume)
    }
    fn poll_events(&mut self) -> Vec<PlayerEvent> {
        self.inner.poll_events()
    }
}

fn core(gone: &Arc<AtomicBool>) -> (tempfile::TempDir, AppCore<Marked>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open_in_memory().unwrap());
    let manager = AddonManager::new(Arc::clone(&db), tmp.path().join("addons"));
    let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
    let player = Marked {
        inner: MockPlayer::new(),
        gone: Arc::clone(gone),
    };
    (tmp, AppCore::new(manager, db, vault, player))
}

#[test]
fn shutdown_returns_only_once_the_player_is_gone() {
    // It returned when the service said it had ended, a moment before the
    // service let go of the core and its player: a program ending then left
    // the player's process running.
    let gone = Arc::new(AtomicBool::new(false));
    let (_tmp, core) = core(&gone);
    let handle = CoreService::spawn(core);
    handle.shutdown();
    assert!(gone.load(Ordering::SeqCst));
}

#[test]
fn letting_go_of_the_handle_ends_the_service_and_its_player() {
    // Whoever holds the handle (the app, a test, a start that failed before
    // a window opened) need not remember to shut it down.
    let gone = Arc::new(AtomicBool::new(false));
    let (_tmp, core) = core(&gone);
    let handle = CoreService::spawn(core);
    drop(handle);
    assert!(gone.load(Ordering::SeqCst));
}
