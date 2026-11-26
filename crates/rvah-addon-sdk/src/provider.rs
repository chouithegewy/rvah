use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    AccountStatus, AddonError, AddonErrorCode, AuthPoll, Credentials, DeviceAuth, Filter,
    ItemDetails, Page, Release, ResolveResult, ScrobbleAction, ScrobbleItem, SourceRequest,
    SubtitleRequest, SubtitleTrack,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Vec<u8>>,
    /// Read at most this many bytes of the answer's body; the rest is left
    /// unread and the answer says it was `truncated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>) -> Self {
        HttpRequest {
            method: "GET".into(),
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            max_bytes: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// The body stops at the request's `max_bytes`; the page went on.
    /// Before `body`, which guests find fastest as the last field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub body: Vec<u8>,
}

/// Host services exposed to add-ons. Every call is capability-checked by the
/// host against the add-on's manifest; add-ons never get raw OS access.
pub trait HostApi: Send + Sync {
    fn http_fetch(&self, req: HttpRequest) -> Result<HttpResponse, AddonError>;
    fn setting_get(&self, key: &str) -> Option<String>;
    fn secret_get(&self, name: &str) -> Result<Option<String>, AddonError>;
    fn storage_get(&self, key: &str) -> Option<Vec<u8>>;
    fn storage_set(&self, key: &str, value: &[u8]) -> Result<(), AddonError>;
    fn storage_delete(&self, key: &str);
    fn log(&self, level: LogLevel, message: &str);
    /// The releases a `sources` call still running has found so far, best
    /// first, for the host to show while it searches on. A later report, and
    /// the call's answer, replace them. Hosts that cannot show them ignore it.
    fn releases_found(&self, _releases: Vec<crate::Release>) {}
    /// Ask the companion app to do `method` with `arg`, and return its
    /// answer, which is JSON text. For add-ons with the `companion`
    /// permission, and only for the methods the host lets an add-on use. A
    /// host without a companion fails the call.
    fn companion_call(&self, _method: &str, _arg: &str) -> Result<String, AddonError> {
        Err(AddonError::new(
            AddonErrorCode::NotFound,
            "no companion app on this host",
        ))
    }
}

fn unimplemented_capability(name: &str) -> AddonError {
    AddonError::new(
        AddonErrorCode::Internal,
        format!("capability not implemented: {name}"),
    )
}

/// The narrow provider interface an add-on implements. Default methods report
/// an internal error so providers only implement declared capabilities.
pub trait AddonProvider {
    fn list(
        &self,
        _ctx: &dyn HostApi,
        _path: Option<&str>,
        _cursor: Option<&str>,
    ) -> Result<Page, AddonError> {
        Err(unimplemented_capability("catalog"))
    }

    fn search(
        &self,
        _ctx: &dyn HostApi,
        _query: &str,
        _filters: &[Filter],
        _cursor: Option<&str>,
    ) -> Result<Page, AddonError> {
        Err(unimplemented_capability("search"))
    }

    fn resolve(
        &self,
        _ctx: &dyn HostApi,
        _item_id: &str,
        _source_id: Option<&str>,
    ) -> Result<ResolveResult, AddonError> {
        Err(unimplemented_capability("resolve"))
    }

    fn account_status(&self, _ctx: &dyn HostApi) -> Result<AccountStatus, AddonError> {
        Err(unimplemented_capability("account_status"))
    }

    /// Details-page information for one item (capability `details`).
    fn details(&self, _ctx: &dyn HostApi, _item_id: &str) -> Result<ItemDetails, AddonError> {
        Err(unimplemented_capability("details"))
    }

    /// Releases of one film or episode (capability `sources`).
    fn sources(
        &self,
        _ctx: &dyn HostApi,
        _request: &SourceRequest,
    ) -> Result<Vec<Release>, AddonError> {
        Err(unimplemented_capability("sources"))
    }

    /// Subtitle files for one film or episode (capability `subtitles`),
    /// the best match first. Each is a file the player can load as it is
    /// (not an archive), with its format.
    fn subtitles(
        &self,
        _ctx: &dyn HostApi,
        _request: &SubtitleRequest,
    ) -> Result<Vec<SubtitleTrack>, AddonError> {
        Err(unimplemented_capability("subtitles"))
    }

    /// Report playback of `item` at `progress` percent (capability
    /// `scrobble`), e.g. to a watch-history service.
    fn scrobble(
        &self,
        _ctx: &dyn HostApi,
        _action: ScrobbleAction,
        _item: &ScrobbleItem,
        _progress: f32,
    ) -> Result<(), AddonError> {
        Err(unimplemented_capability("scrobble"))
    }

    /// Play a release another add-on found (capability `debrid`): a direct
    /// source when it is ready at once, `Unavailable` otherwise. `season`
    /// and `episode` pick the file out of a season pack.
    fn resolve_release(
        &self,
        _ctx: &dyn HostApi,
        _release: &Release,
        _season: Option<u32>,
        _episode: Option<u32>,
    ) -> Result<ResolveResult, AddonError> {
        Err(unimplemented_capability("debrid"))
    }

    /// As [`resolve_release`](Self::resolve_release), with the title's
    /// running time in seconds when the host knows it: what a release's
    /// size means depends on it. Override this to use it; the default
    /// leaves it out.
    fn resolve_release_timed(
        &self,
        ctx: &dyn HostApi,
        release: &Release,
        season: Option<u32>,
        episode: Option<u32>,
        _runtime_secs: Option<u32>,
    ) -> Result<ResolveResult, AddonError> {
        self.resolve_release(ctx, release, season, episode)
    }

    /// Start a device-code sign-in (UC-04, capability `auth`).
    fn auth_begin(&self, _ctx: &dyn HostApi) -> Result<DeviceAuth, AddonError> {
        Err(unimplemented_capability("auth"))
    }

    /// Ask the provider whether the user approved `device_code` yet. On
    /// approval, return the credentials for the host to store.
    fn auth_poll(&self, _ctx: &dyn HostApi, _device_code: &str) -> Result<AuthPoll, AddonError> {
        Err(unimplemented_capability("auth"))
    }

    /// Exchange stored refresh material (read via `secret_get`) for fresh
    /// credentials. The host calls this when an operation fails with
    /// [`AddonErrorCode::Auth`], stores the result, and retries once.
    fn auth_refresh(&self, _ctx: &dyn HostApi) -> Result<Credentials, AddonError> {
        Err(unimplemented_capability("auth"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;
    impl AddonProvider for Nothing {}

    struct NullHost;
    impl HostApi for NullHost {
        fn http_fetch(&self, _req: HttpRequest) -> Result<HttpResponse, AddonError> {
            Err(AddonError::new(AddonErrorCode::PermissionDenied, "no"))
        }
        fn setting_get(&self, _key: &str) -> Option<String> {
            None
        }
        fn secret_get(&self, _name: &str) -> Result<Option<String>, AddonError> {
            Ok(None)
        }
        fn storage_get(&self, _key: &str) -> Option<Vec<u8>> {
            None
        }
        fn storage_set(&self, _key: &str, _value: &[u8]) -> Result<(), AddonError> {
            Ok(())
        }
        fn storage_delete(&self, _key: &str) {}
        fn log(&self, _level: LogLevel, _message: &str) {}
    }

    #[test]
    fn default_provider_methods_report_unimplemented() {
        let p = Nothing;
        let err = p.list(&NullHost, None, None).unwrap_err();
        assert_eq!(err.code, AddonErrorCode::Internal);
        assert!(err.message.contains("catalog"));
        let err = p.resolve(&NullHost, "x", None).unwrap_err();
        assert!(err.message.contains("resolve"));
    }

    #[test]
    fn the_default_host_has_no_companion() {
        let err = NullHost.companion_call("prepare", "{}").unwrap_err();
        assert_eq!(err.code, AddonErrorCode::NotFound);
        assert!(err.message.contains("no companion"), "{}", err.message);
    }
}
