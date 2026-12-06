//! Presentation adapter for RVAH (SDD §4 `rvah-ui`).
//!
//! Three layers keep the toolkit swappable and the logic testable:
//! - [`service`]: `CoreService` runs `AppCore` on its own thread; the UI
//!   talks to it via `CoreRequest`/`CoreEvent` channels.
//! - [`state`]: pure `UiState` + `reduce`/`intent` functions — all screen
//!   logic, no egui types.
//! - [`views`]: thin egui rendering of `UiState`, emitting `UiIntent`s.

#[cfg(unix)]
pub mod companion;
pub mod service;
pub mod sources;
pub mod state;
pub mod views;
pub mod watched;

pub use service::{
    CoreEvent, CoreHandle, CoreRequest, CoreService, PlayerCommand, ReleaseRow, RuntimeFactory,
};
pub use state::{intent, key_intent, reduce, ErrorView, Load, NavKey, Screen, UiIntent, UiState};
pub use views::{RvahApp, VideoSurface};
