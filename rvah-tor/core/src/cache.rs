//! Engine-wide cache accounting, including sparse blocks written in flight.
use crate::engine::lock;
use crate::window::default_budget;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub struct Cache {
    root: PathBuf,
    setting: Mutex<Option<u64>>,
    cap: AtomicU64,
    refreshed: Mutex<Instant>,
}
impl Cache {
    pub(crate) fn new(root: PathBuf, setting: Option<u64>) -> Self {
        let cache = Self {
            root,
            setting: Mutex::new(setting),
            cap: AtomicU64::new(0),
            refreshed: Mutex::new(Instant::now()),
        };
        cache.refresh(true);
        cache
    }
    /// Allocated filesystem bytes, including unverified partial pieces.
    pub fn bytes(&self) -> u64 {
        allocated(&self.root)
    }
    pub(crate) fn outside(&self, path: &Path) -> u64 {
        self.bytes().saturating_sub(allocated(path))
    }
    pub fn cap(&self) -> u64 {
        self.cap.load(Ordering::Relaxed)
    }
    pub(crate) fn set(&self, bytes: Option<u64>) {
        *lock(&self.setting) = bytes;
        self.refresh(true);
    }
    pub(crate) fn refresh(&self, force: bool) {
        let mut last = lock(&self.refreshed);
        if !force && last.elapsed() < Duration::from_secs(10) {
            return;
        }
        let automatic = default_budget(free_bytes(&self.root).saturating_add(self.bytes()));
        let cap = lock(&self.setting).unwrap_or(automatic).min(automatic);
        self.cap.store(cap, Ordering::Relaxed);
        *last = Instant::now();
    }
}
#[cfg(unix)]
fn allocated(path: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        std::fs::read_dir(path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| allocated(&e.path()))
            .sum()
    } else if meta.is_file() {
        meta.blocks().saturating_mul(512)
    } else {
        0
    }
}
#[cfg(not(unix))]
fn allocated(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}
#[cfg(unix)]
fn free_bytes(path: &Path) -> u64 {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return 0;
    };
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: path is NUL-terminated and stats points to valid writable memory.
    if unsafe { libc::statvfs(path.as_ptr(), stats.as_mut_ptr()) } != 0 {
        return 0;
    }
    // SAFETY: successful statvfs initialized stats.
    let stats = unsafe { stats.assume_init() };
    (u128::from(stats.f_bavail) * u128::from(stats.f_frsize)).min(u128::from(u64::MAX)) as u64
}
#[cfg(not(unix))]
fn free_bytes(_path: &Path) -> u64 {
    0
}
