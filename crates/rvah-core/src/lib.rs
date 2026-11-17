//! Use-case orchestration for RVAH: browse/search/resolve flows across
//! installed add-ons, failure counting with quarantine (TC-NFR-005),
//! playback with resume persistence (FR-065), navigation history (FR-042),
//! and favorites.

mod app;
mod artwork;
pub mod debug;
mod errors;
mod nav;
mod playback;

pub use app::{
    AppCore, AuthPrompt, ReleasesSink, SourcesCall, SourcesDone, DEFAULT_FUEL,
    DEFAULT_INVOKE_TIMEOUT, QUARANTINE_THRESHOLD, REFUSALS_KEPT_SECS, RELEASE_TIMEOUT,
    SOURCES_FUEL, SOURCES_TIMEOUT,
};
pub use errors::{CoreError, ErrorClass};
pub use nav::NavHistory;
pub use playback::{
    lock_tracker, PlaybackCapabilities, PlaybackDisplayMetadata, PlaybackLifecycleEvent,
    PlaybackSession, PlaybackSessionId, PlaybackTracker, PreparedPlayback,
};
