//! Shared fixtures for RVAH tests and the developer simulator (STP §5):
//! deterministic providers, manifest/package builders, and re-exported mocks.

mod fixtures;

pub use fixtures::{
    fixture_manifest, mp4_source, write_companion_fixture_package, write_fixture_package,
    write_fixture_package_with_permissions, write_fixture_package_with_secrets,
    write_named_fixture_package, write_web_fixture_package, BadPermissionsProvider,
    CatalogEchoProvider, DebridProvider, DeviceAuthProvider, FailingProvider, LargeCatalogProvider,
    NoopHost, ResolverStaticProvider, ScrobbleRecorder, SlowProvider, StaticDetailsProvider,
    StaticPageProvider, StaticSourcesProvider, StaticSubtitlesProvider, ECHO_FIXTURE_ID,
};
pub use rvah_player::MockPlayer;
