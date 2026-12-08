//! The companion as add-ons reach it, watched for the trouble that is the
//! companion's own. Nothing here depends on how the companion is reached.

use std::sync::Mutex;

use rvah_addon_host::{Companion, CompanionError};

pub const COMPANION_MISSING: &str = "The RVAH Tor companion is not installed";
pub const COMPANION_SILENT: &str = "The RVAH Tor companion does not answer";

/// The way add-ons reach the companion, which remembers when a `prepare`
/// could not be taken for the companion's own reasons: it is missing, it
/// did not answer, Tor is not connected, storage is low, it is busy. The
/// app carried the call, so it knows what the add-on can only pass on:
/// whatever the add-on then answers, no other release would have done
/// better.
pub struct WatchedCompanion {
    inner: std::sync::Arc<dyn Companion>,
    trouble: Mutex<Option<String>>,
}

impl WatchedCompanion {
    pub fn new(inner: std::sync::Arc<dyn Companion>) -> Self {
        Self {
            inner,
            trouble: Mutex::new(None),
        }
    }

    /// Why the companion would not take the last `prepare`, when the reason
    /// was its own; told once.
    pub fn take_trouble(&self) -> Option<String> {
        self.trouble
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }
}

impl Companion for WatchedCompanion {
    fn call(&self, method: &str, arg: &str) -> Result<String, CompanionError> {
        let answer = self.inner.call(method, arg);
        if method == "prepare" {
            *self.trouble.lock().unwrap_or_else(|e| e.into_inner()) = prepare_trouble(&answer);
        }
        answer
    }
}

/// The sentence for a `prepare` the companion would not take for its own
/// reasons; none when it took the stream, and when it turned down what was
/// asked (`bad_request`): that is for the add-on to judge.
fn prepare_trouble(answer: &Result<String, CompanionError>) -> Option<String> {
    match answer {
        Err(CompanionError::Missing) => Some(COMPANION_MISSING.to_owned()),
        Err(CompanionError::Failed(_)) => Some(COMPANION_SILENT.to_owned()),
        Ok(json) => {
            let read: serde_json::Value = match serde_json::from_str(json) {
                Ok(read) => read,
                Err(_) => return Some(COMPANION_SILENT.to_owned()),
            };
            let error = read.get("error")?;
            if error["code"] == "bad_request" {
                return None;
            }
            Some(
                error["message"]
                    .as_str()
                    .filter(|message| !message.is_empty())
                    .unwrap_or("The RVAH Tor companion cannot take a stream now")
                    .to_owned(),
            )
        }
    }
}
