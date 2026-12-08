//! Guest side of ABI v0.1, for add-ons compiled to wasm (feature `guest`).
//!
//! Every host service is one JSON request through the `env.rvah_host_call`
//! import, answered as `{"Ok":…}` or `{"Err":AddonError}`. The [`Host`]
//! trait keeps add-on logic testable natively with a scripted host; on
//! wasm32, [`WasmHost`] is the real one. [`Op`] and [`Response`] are the
//! wire forms of the host's `AddonOp` and `AddonResponse`, and
//! [`export_guest!`](crate::export_guest) defines the two exports the host
//! calls, `rvah_alloc` and `rvah_invoke`.
//!
//! A call gets limited fuel, so answers are decoded straight into their
//! types, never through `serde_json::Value`, and an HTTP body (a JSON array
//! of byte values) is read once, by a small hand-written parser.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    AccountStatus, AddonError, AddonErrorCode, AuthPoll, Credentials, DeviceAuth, Filter,
    HttpResponse, ItemDetails, Page, Release, ResolveResult, ScrobbleAction, ScrobbleItem,
    SourceRequest, SubtitleRequest, SubtitleTrack,
};

pub trait Host {
    /// One host call: the `Ok` payload as JSON text, still undecoded.
    fn call(&self, request: Value) -> Result<Vec<u8>, AddonError>;
}

fn internal(msg: &str) -> AddonError {
    AddonError::new(AddonErrorCode::Internal, msg)
}

fn malformed(msg: &str) -> AddonError {
    AddonError::new(AddonErrorCode::Malformed, msg)
}

/// Decode straight into `T`, never through `serde_json::Value`: fuel per
/// call is limited, and it bounds how much of the history one call reads.
fn decode<T: DeserializeOwned>(payload: &[u8], what: &str) -> Result<T, AddonError> {
    serde_json::from_slice(payload).map_err(|e| internal(&format!("bad {what}: {e}")))
}

/// An `http_fetch` answer with the body left as JSON text, for [`byte_array`].
#[derive(Deserialize)]
struct RawHttpResponse<'a> {
    status: u16,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    truncated: bool,
    #[serde(borrow, default)]
    body: Option<&'a serde_json::value::RawValue>,
}

fn http_response(payload: &[u8]) -> Result<HttpResponse, AddonError> {
    let bad_body = || internal("bad http response body");
    // Only `byte_array` should read a long body, once: the decoder would
    // scan it again just to skip it.
    let (head, body) = match split_body(payload) {
        Some((head, body)) => (head, Some(byte_array(body).ok_or_else(bad_body)?)),
        None => (payload.to_vec(), None),
    };
    let raw: RawHttpResponse =
        serde_json::from_slice(&head).map_err(|e| internal(&format!("bad http response: {e}")))?;
    let body = match (body, raw.body) {
        (Some(body), _) => body,
        (None, Some(body)) => byte_array(body.get()).ok_or_else(bad_body)?,
        (None, None) => Vec::new(),
    };
    Ok(HttpResponse {
        status: raw.status,
        headers: raw.headers,
        truncated: raw.truncated,
        body,
    })
}

/// The answer without its body, and the body array's text, when the host
/// wrote the body compactly as the first field (`{"body":[1,2],…}`, sorted
/// keys) or the last (`{…,"body":[1,2]}`, field order); otherwise `None`.
fn split_body(payload: &[u8]) -> Option<(Vec<u8>, &str)> {
    let is_item = |c: &&u8| c.is_ascii_digit() || **c == b',';
    let (array, head) = if let Some(rest) = payload.strip_prefix(br#"{"body":"#) {
        let len = 1 + rest.get(1..)?.iter().take_while(is_item).count() + 1;
        let (array, after) = rest.split_at_checked(len)?;
        let mut head = b"{".to_vec();
        match after {
            [b'}'] => head.push(b'}'),
            [b',', fields @ ..] => head.extend_from_slice(fields),
            _ => return None,
        }
        (array, head)
    } else {
        let rest = payload.strip_suffix(b"}")?;
        let len = 1
            + rest
                .strip_suffix(b"]")?
                .iter()
                .rev()
                .take_while(is_item)
                .count()
            + 1;
        let (fields, array) = rest.split_at_checked(rest.len().checked_sub(len)?)?;
        let mut head = fields.strip_suffix(br#","body":"#)?.to_vec();
        head.push(b'}');
        (array, head)
    };
    if array.first() != Some(&b'[') || array.last() != Some(&b']') {
        return None;
    }
    Some((head, std::str::from_utf8(array).ok()?))
}

/// `[91,123,34]` → bytes. The ABI sends a body as a JSON array of numbers,
/// and serde's generic sequence path spends several times the fuel per
/// byte of this loop; bodies are most of what a call reads.
fn byte_array(json: &str) -> Option<Vec<u8>> {
    let inner = json.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut bytes = Vec::with_capacity(inner.len() / 3);
    // The number being read, and whether the current item has one yet.
    let mut value: u16 = 0;
    let mut digits = false;
    let mut ended = false;
    for &c in inner.as_bytes() {
        match c {
            b'0'..=b'9' if !ended => {
                value = value * 10 + u16::from(c - b'0');
                if value > 255 {
                    return None;
                }
                digits = true;
            }
            b',' if digits => {
                bytes.push(value as u8);
                value = 0;
                digits = false;
                ended = false;
            }
            b' ' | b'\n' | b'\r' | b'\t' => ended = digits,
            _ => return None,
        }
    }
    if digits {
        bytes.push(value as u8);
    } else if !inner.trim().is_empty() {
        return None;
    }
    Some(bytes)
}

/// `{"value": …}`, the shape of the secret and storage answers.
#[derive(Deserialize)]
struct Answer<T> {
    value: Option<T>,
}

pub fn http_get(
    host: &dyn Host,
    url: &str,
    headers: BTreeMap<String, String>,
) -> Result<HttpResponse, AddonError> {
    http_send(host, "GET", url, headers, None)
}

/// A GET whose answer's body stops after `max_bytes` (the host reads no
/// further), for a page whose useful part is near the top: the answer says
/// whether it was `truncated`.
pub fn http_get_capped(
    host: &dyn Host,
    url: &str,
    headers: BTreeMap<String, String>,
    max_bytes: u64,
) -> Result<HttpResponse, AddonError> {
    let resp = host.call(json!({
        "fn": "http_fetch",
        "req": crate::HttpRequest {
            method: "GET".to_string(),
            url: url.to_string(),
            headers,
            body: None,
            max_bytes: Some(max_bytes),
        },
    }))?;
    http_response(&resp)
}

/// Any request: `DELETE`, `PUT`, a `POST` with a JSON body, …
pub fn http_send(
    host: &dyn Host,
    method: &str,
    url: &str,
    headers: BTreeMap<String, String>,
    body: Option<Vec<u8>>,
) -> Result<HttpResponse, AddonError> {
    let resp = host.call(json!({
        "fn": "http_fetch",
        "req": crate::HttpRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers,
            body,
            max_bytes: None,
        },
    }))?;
    http_response(&resp)
}

/// Like [`http_send`], but an answer longer than `max_answer` bytes as it
/// crosses from the host is put down unread: `Ok(None)`. Reading costs fuel
/// by the byte, and a body crosses as a JSON array of numbers, about 3.5
/// bytes for each of its own; this keeps one large answer from using up a
/// call's fuel.
pub fn http_send_within(
    host: &dyn Host,
    method: &str,
    url: &str,
    headers: BTreeMap<String, String>,
    body: Option<Vec<u8>>,
    max_answer: usize,
) -> Result<Option<HttpResponse>, AddonError> {
    let resp = host.call(json!({
        "fn": "http_fetch",
        "req": crate::HttpRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers,
            body,
            max_bytes: None,
        },
    }))?;
    if resp.len() > max_answer {
        return Ok(None);
    }
    http_response(&resp).map(Some)
}

/// POST `fields` as `application/x-www-form-urlencoded`.
pub fn http_post_form(
    host: &dyn Host,
    url: &str,
    fields: &[(&str, &str)],
) -> Result<HttpResponse, AddonError> {
    let headers = BTreeMap::from([(
        "content-type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    )]);
    http_send(
        host,
        "POST",
        url,
        headers,
        Some(form_encode(fields).into_bytes()),
    )
}

/// `k=v&k=v` with RFC 3986 unreserved characters kept and everything else
/// percent-encoded; also safe for query strings.
pub fn form_encode(fields: &[(&str, &str)]) -> String {
    fn encode(value: &str) -> String {
        value
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn secret_get(host: &dyn Host, name: &str) -> Result<Option<String>, AddonError> {
    let resp = host.call(json!({ "fn": "secret_get", "name": name }))?;
    Ok(decode::<Answer<String>>(&resp, "secret")?.value)
}

/// Report the releases a `sources` call has found so far, best first, so
/// the host can show them while the call searches on. A later report, and
/// the call's answer, replace them. Best effort: a host too old for the
/// call ignores it, and nothing here can fail the search.
pub fn releases_found(host: &dyn Host, releases: &[crate::Release]) {
    let _ = host.call(json!({ "fn": "releases_found", "releases": releases }));
}

/// Ask the companion app, through the host, to do `method` with `arg`, and
/// return its answer, which is JSON text. Needs the `companion` permission;
/// an add-on may use `prepare` and `status`. See [`companion_prepare`] and
/// [`companion_status`].
pub fn companion_call(host: &dyn Host, method: &str, arg: &str) -> Result<String, AddonError> {
    let resp = host.call(json!({ "fn": "companion_call", "method": method, "arg": arg }))?;
    decode::<Answer<String>>(&resp, "companion answer")?
        .value
        .ok_or_else(|| internal("the companion answered nothing"))
}

/// Have the companion app prepare a stream, and return its id. The call
/// returns at once: the host waits for the stream and plays it. Put the id
/// in a source with [`Protocol::companion_reference`](crate::Protocol::companion_reference).
pub fn companion_prepare(
    host: &dyn Host,
    request: &crate::CompanionPrepare,
) -> Result<String, AddonError> {
    let arg = serde_json::to_string(request).map_err(|e| internal(&format!("prepare: {e}")))?;
    let answer: Value = serde_json::from_str(&companion_call(host, "prepare", &arg)?)
        .map_err(|e| malformed(&format!("the companion's answer: {e}")))?;
    if let Some(id) = answer["stream_id"].as_str() {
        return Ok(id.to_string());
    }
    match answer["error"]["message"].as_str() {
        Some(message) => Err(internal(message).user_visible()),
        None => Err(malformed("the companion's answer has no stream id")),
    }
}

/// The status of a stream the companion prepared, as the companion gives
/// it: `state` is `starting`, `ready` or `dead`.
pub fn companion_status(host: &dyn Host, stream_id: &str) -> Result<Value, AddonError> {
    serde_json::from_str(&companion_call(host, "status", stream_id)?)
        .map_err(|e| malformed(&format!("the companion's status: {e}")))
}

/// The time in Unix seconds, or `None` from a host too old to say.
pub fn now_unix(host: &dyn Host) -> Option<u64> {
    let resp = host.call(json!({ "fn": "now" })).ok()?;
    decode::<Answer<u64>>(&resp, "time").ok()?.value
}

/// A Unix time's UTC date, `YYYY-MM-DD`.
pub fn civil_date(unix: u64) -> String {
    // Howard Hinnant's days-to-civil, for days since 1970-01-01.
    let days = (unix / 86_400) as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The add-on's setting `key` (its manifest default until the user changes it).
pub fn setting_get(host: &dyn Host, key: &str) -> Result<Option<String>, AddonError> {
    let resp = host.call(json!({ "fn": "setting_get", "key": key }))?;
    Ok(decode::<Answer<String>>(&resp, "setting")?.value)
}

pub fn storage_get(host: &dyn Host, key: &str) -> Result<Option<Vec<u8>>, AddonError> {
    let resp = host.call(json!({ "fn": "storage_get", "key": key }))?;
    Ok(decode::<Answer<Vec<u8>>>(&resp, "storage")?.value)
}

pub fn storage_set(host: &dyn Host, key: &str, value: &[u8]) -> Result<(), AddonError> {
    host.call(json!({ "fn": "storage_set", "key": key, "value": value }))?;
    Ok(())
}

pub fn log(host: &dyn Host, message: &str) {
    let _ = host.call(json!({ "fn": "log", "level": "info", "message": message }));
}

/// The real host, reached through the wasm import.
#[cfg(target_arch = "wasm32")]
pub struct WasmHost;

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
extern "C" {
    fn rvah_host_call(ptr: i32, len: i32) -> i64;
}

#[cfg(target_arch = "wasm32")]
impl Host for WasmHost {
    fn call(&self, request: Value) -> Result<Vec<u8>, AddonError> {
        let bytes = serde_json::to_vec(&request)
            .map_err(|e| internal(&format!("encode host call: {e}")))?;
        let packed = unsafe { rvah_host_call(bytes.as_ptr() as i32, bytes.len() as i32) };
        if packed == 0 {
            return Err(internal("host call plumbing failed"));
        }
        let ptr = (packed >> 32) as u32 as usize;
        let len = packed as u32 as usize;
        // The host wrote the response through our own rvah_alloc.
        let response = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
        ok_payload(response)
    }
}

/// The payload of a host answer, still undecoded. The host writes
/// `{"Ok":…}` compactly, so the payload is cut out without scanning it (a
/// scan of a long body costs as much fuel as decoding it); anything else
/// is decoded in full.
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn ok_payload(response: &[u8]) -> Result<Vec<u8>, AddonError> {
    if let Some(payload) = response
        .strip_prefix(br#"{"Ok":"#)
        .and_then(|rest| rest.strip_suffix(b"}"))
    {
        return Ok(payload.to_vec());
    }
    #[derive(Deserialize)]
    enum Envelope<'a> {
        Ok(#[serde(borrow)] &'a serde_json::value::RawValue),
        Err(AddonError),
    }
    let envelope: Envelope = serde_json::from_slice(response)
        .map_err(|e| internal(&format!("decode host response: {e}")))?;
    match envelope {
        Envelope::Ok(payload) => Ok(payload.get().as_bytes().to_vec()),
        Envelope::Err(err) => Err(err),
    }
}

/// A scripted [`Host`] for add-on unit tests: canned HTTP answers by exact
/// URL (anything else is a 404), in-memory secrets, settings and storage,
/// and a record of every request. Answers are encoded as the real host
/// encodes them, so the decoders above are exercised too.
#[derive(Default)]
pub struct ScriptedHost {
    pub http: BTreeMap<String, (u16, Vec<u8>)>,
    /// Response headers for a routed URL.
    pub response_headers: BTreeMap<String, BTreeMap<String, String>>,
    pub secrets: BTreeMap<String, String>,
    pub settings: BTreeMap<String, String>,
    pub storage: std::sync::Mutex<BTreeMap<String, Vec<u8>>>,
    /// What `now` answers; `None` acts like a host without the call.
    pub now: Option<u64>,
    requests: std::sync::Mutex<Vec<crate::HttpRequest>>,
    found: std::sync::Mutex<Vec<Vec<crate::Release>>>,
    /// What the companion answers next, by method, in order.
    companion: std::sync::Mutex<std::collections::VecDeque<(String, String)>>,
    companion_calls: std::sync::Mutex<Vec<(String, String)>>,
}

impl ScriptedHost {
    /// Answer GETs of `url` with `status` and `body` as JSON.
    pub fn route(&mut self, url: &str, status: u16, body: &impl Serialize) {
        let body = serde_json::to_vec(body).expect("route body serializes");
        self.http.insert(url.to_string(), (status, body));
    }

    /// Like [`route`](Self::route), also answering with `headers`.
    pub fn route_with_headers(
        &mut self,
        url: &str,
        status: u16,
        headers: &[(&str, &str)],
        body: &impl Serialize,
    ) {
        self.route(url, status, body);
        self.response_headers.insert(
            url.to_string(),
            headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<crate::HttpRequest> {
        self.requests.lock().expect("requests lock").clone()
    }

    /// The URL of every request so far, in order.
    pub fn urls(&self) -> Vec<String> {
        self.requests().into_iter().map(|r| r.url).collect()
    }

    /// Every [`releases_found`] report so far, in order.
    pub fn found(&self) -> Vec<Vec<crate::Release>> {
        self.found.lock().expect("found lock").clone()
    }

    /// A companion that answers these `(method, json)` pairs, in order. A
    /// call that is not the next one scripted fails, as every call does on
    /// a host without a companion.
    pub fn with_companion(self, answers: Vec<(&str, &str)>) -> Self {
        *self.companion.lock().expect("companion lock") = answers
            .into_iter()
            .map(|(method, json)| (method.to_string(), json.to_string()))
            .collect();
        self
    }

    /// Every companion call so far, as `(method, arg)`, in order.
    pub fn companion_calls(&self) -> Vec<(String, String)> {
        self.companion_calls.lock().expect("companion lock").clone()
    }
}

impl Host for ScriptedHost {
    fn call(&self, request: Value) -> Result<Vec<u8>, AddonError> {
        let answer = match request["fn"].as_str() {
            Some("http_fetch") => {
                let req: crate::HttpRequest = serde_json::from_value(request["req"].clone())
                    .map_err(|e| internal(&format!("scripted host: {e}")))?;
                let (status, mut body) = self
                    .http
                    .get(&req.url)
                    .cloned()
                    .unwrap_or((404, b"not routed".to_vec()));
                let cap = req.max_bytes.map_or(usize::MAX, |n| n as usize);
                let truncated = body.len() > cap;
                body.truncate(cap);
                let headers = self
                    .response_headers
                    .get(&req.url)
                    .cloned()
                    .unwrap_or_default();
                self.requests.lock().expect("requests lock").push(req);
                serde_json::to_value(HttpResponse {
                    status,
                    headers,
                    truncated,
                    body,
                })
                .expect("answer serializes")
            }
            Some("secret_get") => {
                json!({ "value": request["name"].as_str().and_then(|n| self.secrets.get(n)) })
            }
            Some("setting_get") => {
                json!({ "value": request["key"].as_str().and_then(|k| self.settings.get(k)) })
            }
            Some("storage_get") => {
                let storage = self.storage.lock().expect("storage lock");
                json!({ "value": request["key"].as_str().and_then(|k| storage.get(k)) })
            }
            Some("storage_set") => {
                let value: Vec<u8> = serde_json::from_value(request["value"].clone())
                    .map_err(|e| internal(&format!("scripted host: {e}")))?;
                let key = request["key"].as_str().unwrap_or_default().to_string();
                self.storage
                    .lock()
                    .expect("storage lock")
                    .insert(key, value);
                Value::Null
            }
            Some("log") => Value::Null,
            Some("releases_found") => {
                let releases: Vec<crate::Release> =
                    serde_json::from_value(request["releases"].clone())
                        .map_err(|e| internal(&format!("scripted host: {e}")))?;
                self.found.lock().expect("found lock").push(releases);
                Value::Null
            }
            Some("companion_call") => {
                let method = request["method"].as_str().unwrap_or_default().to_string();
                let arg = request["arg"].as_str().unwrap_or_default().to_string();
                let mut scripted = self.companion.lock().expect("companion lock");
                if scripted.front().is_none_or(|(next, _)| *next != method) {
                    return Err(AddonError::new(
                        AddonErrorCode::NotFound,
                        "scripted host: no companion answer for this call",
                    ));
                }
                let (_, answer) = scripted.pop_front().expect("checked above");
                self.companion_calls
                    .lock()
                    .expect("companion lock")
                    .push((method, arg));
                json!({ "value": answer })
            }
            Some("now") => match self.now {
                Some(now) => json!({ "value": now }),
                None => return Err(internal("scripted host: no clock")),
            },
            other => return Err(internal(&format!("scripted host: no {other:?}"))),
        };
        // Encoded like the real host: sorted keys, compact.
        Ok(serde_json::to_vec(&answer).expect("answer serializes"))
    }
}

/// The host's `AddonOp` as a guest reads it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    List {
        path: Option<String>,
        cursor: Option<String>,
    },
    Search {
        query: String,
        #[serde(default)]
        filters: Vec<Filter>,
        cursor: Option<String>,
    },
    Resolve {
        item_id: String,
        source_id: Option<String>,
    },
    AccountStatus,
    AuthBegin,
    AuthPoll {
        device_code: String,
    },
    AuthRefresh,
    Details {
        item_id: String,
    },
    Sources {
        request: SourceRequest,
    },
    ResolveRelease {
        release: Release,
        season: Option<u32>,
        episode: Option<u32>,
        /// The title's running time in seconds, when the host knows it.
        #[serde(default)]
        runtime_secs: Option<u32>,
    },
    Scrobble {
        action: ScrobbleAction,
        item: ScrobbleItem,
        progress: f32,
    },
    Subtitles {
        request: SubtitleRequest,
    },
}

/// A guest's answer, in the host's `AddonResponse` wire form.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Response {
    Page(Page),
    Resolve(ResolveResult),
    Account(AccountStatus),
    DeviceAuth(DeviceAuth),
    AuthPoll(AuthPoll),
    Credentials(Credentials),
    Details(Box<ItemDetails>),
    Releases(Vec<Release>),
    Subtitles(Vec<SubtitleTrack>),
    Done,
}

/// The op the host sent, or a `Malformed` error.
pub fn read_op(input: &[u8]) -> Result<Op, AddonError> {
    serde_json::from_slice(input)
        .map_err(|e| AddonError::new(AddonErrorCode::Malformed, format!("op: {e}")))
}

/// `rvah_alloc`: a buffer for the host to write into. Leaked on purpose:
/// the store lives for one invocation only.
pub fn alloc(len: i32) -> i32 {
    let mut buf = vec![0u8; len.max(0) as usize];
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr as i32
}

/// `rvah_invoke`: hand the op the host wrote at `ptr` to `dispatch`, and
/// return the answer's address and length packed into one `i64`.
#[cfg(target_arch = "wasm32")]
pub fn invoke(
    ptr: i32,
    len: i32,
    dispatch: impl FnOnce(&[u8], &dyn Host) -> Result<Response, AddonError>,
) -> i64 {
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len.max(0) as usize) };
    let result = dispatch(input, &WasmHost);
    let out = serde_json::to_vec(&result).unwrap_or_default();
    if out.is_empty() {
        return 0;
    }
    let out_ptr = alloc(out.len() as i32);
    unsafe {
        std::ptr::copy_nonoverlapping(out.as_ptr(), out_ptr as *mut u8, out.len());
    }
    (((out_ptr as u64) << 32) | out.len() as u64) as i64
}

/// Define the ABI exports, `rvah_alloc` and (on wasm32) `rvah_invoke`,
/// around `dispatch: fn(&[u8], &dyn Host) -> Result<Response, AddonError>`.
#[macro_export]
macro_rules! export_guest {
    ($dispatch:path) => {
        #[no_mangle]
        pub extern "C" fn rvah_alloc(len: i32) -> i32 {
            $crate::guest::alloc(len)
        }

        #[cfg(target_arch = "wasm32")]
        #[no_mangle]
        pub extern "C" fn rvah_invoke(ptr: i32, len: i32) -> i64 {
            $crate::guest::invoke(ptr, len, $dispatch)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_guest_reads_the_runtime_of_a_release_to_resolve() {
        let op = |extra: &str| {
            let hash = "a".repeat(40);
            let json = format!(
                r#"{{"op":"resolve_release","release":{{"name":"Film","info_hash":"{hash}"}}{extra}}}"#
            );
            read_op(json.as_bytes()).unwrap()
        };
        match op(r#","season":1,"episode":2,"runtime_secs":2700"#) {
            Op::ResolveRelease {
                season,
                episode,
                runtime_secs,
                ..
            } => assert_eq!(
                (season, episode, runtime_secs),
                (Some(1), Some(2), Some(2700))
            ),
            other => panic!("{other:?}"),
        }
        // A host from before the field: the runtime is simply not known.
        match op("") {
            Op::ResolveRelease { runtime_secs, .. } => assert_eq!(runtime_secs, None),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_guest_reads_an_operation_that_carries_more_than_it_knows() {
        // What keeps an add-on working under a newer host: a field it has
        // never heard of is passed over, in the operation and in the release.
        let hash = "a".repeat(40);
        let json = format!(
            r#"{{"op":"resolve_release","release":{{"name":"Film","info_hash":"{hash}","one_day":[1,2]}},"season":1,"a_later_field":{{"x":true}}}}"#
        );
        match read_op(json.as_bytes()).unwrap() {
            Op::ResolveRelease {
                release, season, ..
            } => {
                assert_eq!(release.info_hash, hash);
                assert_eq!(season, Some(1));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn scripted_host_honours_max_bytes() {
        let mut host = ScriptedHost::default();
        host.http
            .insert("https://ex.com/p".into(), (200, vec![b'y'; 500]));
        let resp = http_get_capped(&host, "https://ex.com/p", BTreeMap::new(), 64).unwrap();
        assert_eq!(resp.body.len(), 64);
        assert!(resp.truncated);
        assert_eq!(host.requests()[0].max_bytes, Some(64));
    }

    #[test]
    fn byte_arrays_decode_like_serde_does() {
        let all: Vec<u8> = (0..=255).collect();
        for bytes in [Vec::new(), vec![0], vec![255, 0, 9], all] {
            let json = serde_json::to_string(&bytes).unwrap();
            assert_eq!(byte_array(&json), Some(bytes));
        }
        assert_eq!(
            byte_array(" [ 1, 22 ,\n333 ] ".replace("333", "200").as_str()),
            Some(vec![1, 22, 200])
        );
    }

    #[test]
    fn malformed_byte_arrays_are_rejected() {
        for bad in [
            "", "[", "1,2", "[256]", "[1,]", "[,1]", "[1,,2]", "[1 2]", "[-1]", "[1.5]", "[\"a\"]",
            "[1e2]",
        ] {
            assert_eq!(byte_array(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn host_answers_yield_their_payload_or_error() {
        assert_eq!(
            ok_payload(br#"{"Ok":{"value":"x"}}"#).unwrap(),
            br#"{"value":"x"}"#
        );
        assert_eq!(ok_payload(br#"{"Ok":null}"#).unwrap(), b"null");
        assert_eq!(ok_payload(br#"{ "Ok" : [1] }"#).unwrap(), b"[1]");
        let err = ok_payload(
            br#"{"Err":{"code":"auth","message":"no","retryable":false,"user_visible":true}}"#,
        )
        .unwrap_err();
        assert_eq!(err.code, AddonErrorCode::Auth);
        assert!(ok_payload(b"garbage").is_err());
    }

    #[test]
    fn the_scripted_host_answers_like_the_real_one() {
        let mut host = ScriptedHost::default();
        host.route("https://api.example.com/a", 200, &json!({ "ok": true }));
        host.secrets.insert("key".into(), "s3cret".into());
        host.settings.insert("region".into(), "US".into());
        let resp = http_get(&host, "https://api.example.com/a", BTreeMap::new()).unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, br#"{"ok":true}"#);
        assert_eq!(
            http_get(&host, "https://api.example.com/b", BTreeMap::new())
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            host.urls(),
            ["https://api.example.com/a", "https://api.example.com/b"]
        );
        assert_eq!(secret_get(&host, "key").unwrap().as_deref(), Some("s3cret"));
        assert_eq!(secret_get(&host, "other").unwrap(), None);
        assert_eq!(setting_get(&host, "region").unwrap().as_deref(), Some("US"));
        storage_set(&host, "k", b"v").unwrap();
        assert_eq!(storage_get(&host, "k").unwrap().as_deref(), Some(&b"v"[..]));
    }

    #[test]
    fn an_answer_too_long_to_read_is_put_down() {
        let mut host = ScriptedHost::default();
        let url = "https://api.example.com/big";
        host.route(url, 200, &"x".repeat(1_000));
        let get = |max| http_send_within(&host, "GET", url, BTreeMap::new(), None, max).unwrap();
        // About 3.5 bytes cross for each byte of the body.
        assert!(get(2_000).is_none());
        let resp = get(10_000).expect("within the limit");
        assert_eq!((resp.status, resp.body.len()), (200, 1_002));
    }

    #[test]
    fn the_time_comes_from_the_host_as_a_date() {
        let mut host = ScriptedHost::default();
        assert_eq!(now_unix(&host), None);
        host.now = Some(1_791_590_400 + 3_600);
        assert_eq!(now_unix(&host), Some(1_791_594_000));
        for (unix, date) in [
            (0, "1970-01-01"),
            (86_399, "1970-01-01"),
            (951_782_400, "2000-02-29"),
            (1_735_689_599, "2024-12-31"),
            (1_791_590_400, "2026-10-10"),
        ] {
            assert_eq!(civil_date(unix), date, "{unix}");
        }
    }

    #[test]
    fn http_answers_keep_status_headers_and_body() {
        let payload = br#"{"status":404,"headers":{"x-total-count":"7"},"body":[104,105]}"#;
        let resp = http_response(payload).unwrap();
        assert_eq!(resp.status, 404);
        assert_eq!(resp.headers["x-total-count"], "7");
        assert_eq!(resp.body, b"hi");
        assert!(http_response(br#"{"status":204}"#).unwrap().body.is_empty());
        let resp = http_response(br#"{"status":200,"body":[]}"#).unwrap();
        assert!(resp.body.is_empty());
    }

    #[test]
    fn the_body_is_cut_off_without_being_scanned() {
        for (payload, head) in [
            (
                &br#"{"body":[1,22],"headers":{"a":"b"},"status":200}"#[..],
                &br#"{"headers":{"a":"b"},"status":200}"#[..],
            ),
            (br#"{"body":[1,22]}"#, br#"{}"#),
            (
                br#"{"status":200,"headers":{"a":"b"},"body":[1,22]}"#,
                br#"{"status":200,"headers":{"a":"b"}}"#,
            ),
        ] {
            let (cut, body) = split_body(payload).unwrap();
            assert_eq!(cut, head, "{}", String::from_utf8_lossy(payload));
            assert_eq!(body, "[1,22]");
        }
        // A header that looks like a body is still a header.
        let tricky = br#"{"body":[7],"headers":{"x":",\"body\":[9]"},"status":200}"#;
        let resp = http_response(tricky).unwrap();
        assert_eq!(resp.headers["x"], r#","body":[9]"#);
        assert_eq!(resp.body, [7]);
        let tricky = br#"{"headers":{"x":"{\"body\":[9]"},"status":200}"#;
        assert!(split_body(tricky).is_none());
        assert!(http_response(tricky).unwrap().body.is_empty());
        // Not a compact shape: decoded in full instead.
        for other in [
            &br#"{"status":200}"#[..],
            br#"{"headers":{},"body":[1],"status":200}"#,
            br#"{"status":200, "body": [1] }"#,
            br#"{"body":[1 ],"status":200}"#,
        ] {
            assert!(
                split_body(other).is_none(),
                "{}",
                String::from_utf8_lossy(other)
            );
            http_response(other).unwrap();
        }
    }

    #[test]
    fn an_add_on_prepares_a_stream_and_reads_its_status() {
        let host = ScriptedHost::default().with_companion(vec![
            ("prepare", r#"{"stream_id":"0123456789abcdef"}"#),
            ("status", r#"{"state":"starting","stage":"peers"}"#),
        ]);
        let request = crate::CompanionPrepare {
            info_hash: "a".repeat(40),
            name: "A film".into(),
            season: None,
            episode: None,
            runtime_s: Some(5400),
            trackers: vec!["https://tracker.invalid/announce".into()],
        };
        assert_eq!(
            companion_prepare(&host, &request).unwrap(),
            "0123456789abcdef"
        );
        let status = companion_status(&host, "0123456789abcdef").unwrap();
        assert_eq!(status["state"], "starting");
        // What the host was asked: the request as JSON, then the bare id.
        let calls = host.companion_calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "prepare");
        let sent: crate::CompanionPrepare = serde_json::from_str(&calls[0].1).unwrap();
        assert_eq!(sent, request);
        assert_eq!(
            calls[1],
            ("status".to_string(), "0123456789abcdef".to_string())
        );
        // Nothing more is scripted: the call fails as it does without a companion.
        assert!(companion_status(&host, "0123456789abcdef").is_err());
    }

    #[test]
    fn a_companion_error_reaches_the_add_on_with_its_message() {
        let host = ScriptedHost::default().with_companion(vec![
            (
                "prepare",
                r#"{"error":{"code":"low_storage","message":"not enough room"}}"#,
            ),
            ("prepare", r#"{"something":"else"}"#),
        ]);
        let request = crate::CompanionPrepare {
            info_hash: "a".repeat(40),
            name: "A film".into(),
            season: Some(1),
            episode: Some(2),
            runtime_s: None,
            trackers: Vec::new(),
        };
        let err = companion_prepare(&host, &request).unwrap_err();
        assert!(err.message.contains("not enough room"), "{}", err.message);
        assert!(err.user_visible);
        // An answer that is neither a stream nor an error is malformed.
        let err = companion_prepare(&host, &request).unwrap_err();
        assert_eq!(err.code, AddonErrorCode::Malformed);
    }
}
