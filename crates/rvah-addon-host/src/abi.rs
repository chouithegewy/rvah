//! Shared pieces of the `.rvah` guest ABI v0.1 (see `wasm_runtime` for the
//! contract). Both sandboxes (Wasmtime on desktop, Wasmi on Android) use
//! this single implementation so their host-call semantics cannot drift.

use rvah_addon_sdk::{AddonError, AddonErrorCode, HostApi, LogLevel};

/// Guest memory range for a wasm32 `(ptr, len)` pair. Both are unsigned in
/// the guest's view, and the sum is checked so hostile values cannot
/// overflow (or panic in debug builds) on any host.
pub(crate) fn guest_range(ptr: i32, len: i32) -> Option<std::ops::Range<usize>> {
    let start = ptr as u32 as usize;
    Some(start..start.checked_add(len as u32 as usize)?)
}

fn parse_level(level: Option<&str>) -> LogLevel {
    match level {
        Some("error") => LogLevel::Error,
        Some("warn") => LogLevel::Warn,
        Some("debug") => LogLevel::Debug,
        Some("trace") => LogLevel::Trace,
        _ => LogLevel::Info,
    }
}

/// ABI v0.1 host-call dispatch: JSON request in, JSON `{"Ok":…}/{"Err":…}`
/// response out. Pure translation — capability and permission policy lives
/// entirely in the [`HostApi`] implementation (the bridge).
pub(crate) fn dispatch_host_call(host: &dyn HostApi, request: &[u8]) -> Vec<u8> {
    use rvah_addon_sdk::HttpRequest;
    use serde_json::{json, Value};

    #[derive(serde::Deserialize)]
    #[serde(tag = "fn", rename_all = "snake_case")]
    enum HostCall {
        HttpFetch {
            req: HttpRequest,
        },
        SettingGet {
            key: String,
        },
        SecretGet {
            name: String,
        },
        StorageGet {
            key: String,
        },
        StorageSet {
            key: String,
            value: Vec<u8>,
        },
        StorageDelete {
            key: String,
        },
        Log {
            #[serde(default)]
            level: Option<String>,
            message: String,
        },
        /// The time, in Unix seconds: add-ons have no clock of their own.
        Now,
        /// A `sources` call's releases so far, for the host to show early.
        ReleasesFound {
            releases: Vec<rvah_addon_sdk::Release>,
        },
        /// A question for the companion app; its answer is JSON text.
        CompanionCall {
            method: String,
            arg: String,
        },
    }

    fn ok(value: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({ "Ok": value })).expect("host response serializes")
    }
    fn err(error: &AddonError) -> Vec<u8> {
        serde_json::to_vec(&json!({ "Err": error })).expect("host error serializes")
    }

    let call: HostCall = match serde_json::from_slice(request) {
        Ok(call) => call,
        Err(e) => {
            return err(&AddonError::new(
                AddonErrorCode::Malformed,
                format!("host call: {e}"),
            ))
        }
    };
    match call {
        HostCall::HttpFetch { req } => match host.http_fetch(req) {
            Ok(resp) => ok(serde_json::to_value(resp).expect("response serializes")),
            Err(e) => err(&e),
        },
        HostCall::SettingGet { key } => ok(json!({ "value": host.setting_get(&key) })),
        HostCall::SecretGet { name } => match host.secret_get(&name) {
            Ok(value) => ok(json!({ "value": value })),
            Err(e) => err(&e),
        },
        HostCall::StorageGet { key } => ok(json!({ "value": host.storage_get(&key) })),
        HostCall::StorageSet { key, value } => match host.storage_set(&key, &value) {
            Ok(()) => ok(Value::Null),
            Err(e) => err(&e),
        },
        HostCall::StorageDelete { key } => {
            host.storage_delete(&key);
            ok(Value::Null)
        }
        HostCall::Log { level, message } => {
            host.log(parse_level(level.as_deref()), &message);
            ok(Value::Null)
        }
        HostCall::Now => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            ok(json!({ "value": now }))
        }
        HostCall::ReleasesFound { releases } => {
            host.releases_found(releases);
            ok(Value::Null)
        }
        HostCall::CompanionCall { method, arg } => match host.companion_call(&method, &arg) {
            Ok(answer) => ok(json!({ "value": answer })),
            Err(e) => err(&e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rvah_addon_sdk::{HttpRequest, HttpResponse};

    struct Silent;
    impl HostApi for Silent {
        fn http_fetch(&self, _req: HttpRequest) -> Result<HttpResponse, AddonError> {
            Err(AddonError::new(
                AddonErrorCode::PermissionDenied,
                "no network",
            ))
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
    fn add_ons_can_ask_the_time() {
        let answer: serde_json::Value =
            serde_json::from_slice(&dispatch_host_call(&Silent, br#"{"fn":"now"}"#)).unwrap();
        let now = answer["Ok"]["value"].as_u64().unwrap();
        // After 2026-01-01, before 2100.
        assert!((1_767_225_600..4_102_444_800).contains(&now), "{now}");
    }

    #[test]
    fn a_companion_call_reaches_the_host() {
        struct WithCompanion(std::sync::Mutex<Vec<(String, String)>>);
        impl HostApi for WithCompanion {
            fn http_fetch(&self, req: HttpRequest) -> Result<HttpResponse, AddonError> {
                Silent.http_fetch(req)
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
            fn companion_call(&self, method: &str, arg: &str) -> Result<String, AddonError> {
                self.0
                    .lock()
                    .unwrap()
                    .push((method.to_string(), arg.to_string()));
                Ok(r#"{"state":"starting"}"#.to_string())
            }
        }
        let host = WithCompanion(Default::default());
        let request = br#"{"fn":"companion_call","method":"status","arg":"0123456789abcdef"}"#;
        let answer: serde_json::Value =
            serde_json::from_slice(&dispatch_host_call(&host, request)).unwrap();
        assert_eq!(answer["Ok"]["value"], r#"{"state":"starting"}"#);
        assert_eq!(
            *host.0.lock().unwrap(),
            vec![("status".to_string(), "0123456789abcdef".to_string())]
        );
        // A host without a companion answers with its error.
        let answer: serde_json::Value =
            serde_json::from_slice(&dispatch_host_call(&Silent, request)).unwrap();
        assert_eq!(answer["Err"]["code"], "not_found");
    }

    #[test]
    fn releases_found_so_far_reach_the_host() {
        struct Collecting(std::sync::Mutex<Vec<Vec<rvah_addon_sdk::Release>>>);
        impl HostApi for Collecting {
            fn http_fetch(&self, req: HttpRequest) -> Result<HttpResponse, AddonError> {
                Silent.http_fetch(req)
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
            fn releases_found(&self, releases: Vec<rvah_addon_sdk::Release>) {
                self.0.lock().unwrap().push(releases);
            }
        }
        let host = Collecting(Default::default());
        let call = br#"{"fn":"releases_found","releases":[{"name":"A 1080p","info_hash":"aa"}]}"#;
        let answer: serde_json::Value =
            serde_json::from_slice(&dispatch_host_call(&host, call)).unwrap();
        assert_eq!(answer, serde_json::json!({ "Ok": null }));
        let found = host.0.into_inner().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0][0].name, "A 1080p");

        // A host that cannot show them still answers, so the guest goes on.
        let answer: serde_json::Value =
            serde_json::from_slice(&dispatch_host_call(&Silent, call)).unwrap();
        assert_eq!(answer, serde_json::json!({ "Ok": null }));
    }
}
