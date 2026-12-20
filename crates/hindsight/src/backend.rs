//! `createHindsightBackend` of `ultron/memory.ts`: the native Hindsight 0.9.2 document endpoints of one bank.
//!
//! Every call is one request under `<base>/v1/default/banks/<bank>`, with `content-type: application/json` (also on
//! GET and DELETE, as TS sends it) and the configured headers; no retries. Errors are memory error codes only, never
//! a body, URL or cause: a non-2xx answer, a refused redirect or no answer is HTTP_ERROR, a body that is not JSON
//! (or empty) INVALID_RESPONSE, a body over the limit RESPONSE_TOO_LARGE, the per-request timeout TIMEOUT and the
//! caller's signal ABORTED. With `ensure_bank` the bank is created (idempotent PUT `{}`) before the first call; a
//! failed creation is retried on the next call rather than remembered.

use blocking_http::{HttpRequest, ReqwestTransport, Transport, TransportError};
use jsrt::utf16;
use kernel::Signal;
use kernel_apis::MemoryBackend;
use kernel_apis::memory::{ErrorCode, MemoryError};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ultron_encoding::Url;
use ultron_json::{JsonMap, JsonValue};

const MAX_URL_UTF16_UNITS: usize = 8192;
const MAX_SEGMENT_UTF16_UNITS: usize = 2048;
const DEFAULT_TIMEOUT_MS: f64 = 10_000.0;
const MAX_TIMEOUT_MS: f64 = 120_000.0;
const DEFAULT_MAX_RESPONSE_BYTES: f64 = 1_048_576.0;
const MAX_RESPONSE_BYTES_LIMIT: f64 = 16_777_216.0;

/// `HindsightBackendOptions` of memory.ts. Numbers are JavaScript numbers: they must be safe integers in range.
#[derive(Clone)]
pub struct HindsightOptions {
    pub base_url: String,
    pub bank_id: String,
    /// Scope ("session", "project", "global") -> identity tags.
    pub scope_tags: JsonMap,
    /// Extra request headers, as `new Headers(record)` takes them.
    pub headers: Vec<(String, String)>,
    /// Default 10 000; 1..=120 000.
    pub timeout_ms: Option<f64>,
    /// Default 1 MiB; 1..=16 MiB.
    pub max_response_bytes: Option<f64>,
    /// Create the bank before the first call.
    pub ensure_bank: bool,
    /// The HTTP stack; `None`: [`ReqwestTransport`].
    pub transport: Option<Arc<dyn Transport>>,
}

impl HindsightOptions {
    pub fn new(
        base_url: impl Into<String>,
        bank_id: impl Into<String>,
        scope_tags: JsonMap,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            bank_id: bank_id.into(),
            scope_tags,
            headers: Vec::new(),
            timeout_ms: None,
            max_response_bytes: None,
            ensure_bank: false,
            transport: None,
        }
    }
}

pub struct HindsightBackend {
    namespace: String,
    filters: JsonMap,
    headers: Vec<(String, String)>,
    timeout: Duration,
    max_bytes: usize,
    ensure_bank: bool,
    bank_ready: Mutex<bool>,
    transport: Arc<dyn Transport>,
}

fn safe_integer_in(value: f64, min: f64, max: f64) -> bool {
    jsrt::number::is_safe_integer(value) && (min..=max).contains(&value)
}

/// A path segment: a non-blank id other than "." and "..", at most 2048 UTF-16 units, URI-component encoded.
fn segment(value: &str) -> Result<String, MemoryError> {
    let invalid = jsrt::string::trim(value).is_empty()
        || value == "."
        || value == ".."
        || utf16::len(value) > MAX_SEGMENT_UTF16_UNITS;
    if invalid {
        return Err(MemoryError::code(ErrorCode::InvalidConfig));
    }

    Ok(jsrt::uri::encode_component(value))
}

/// `/(?:^|:)<scope>:[^\s:][^\s]*$/`.
fn names_scope(tag: &str, scope: &str) -> bool {
    let prefix = format!("{scope}:");
    tag.char_indices().any(|(offset, _)| {
        let at_boundary = offset == 0 || tag[..offset].ends_with(':');
        if !at_boundary {
            return false;
        }
        let Some(rest) = tag[offset..].strip_prefix(&prefix) else {
            return false;
        };
        let mut chars = rest.chars();
        let valid_first = chars
            .next()
            .is_some_and(|first| !jsrt::string::is_space(first) && first != ':');
        valid_first && !chars.any(jsrt::string::is_space)
    })
}

/// `scopeTags(value, scope)`: unique non-blank strings, one of which names the scope.
fn scope_tags(value: &JsonValue, scope: &str) -> Result<JsonValue, MemoryError> {
    let tags: Option<Vec<&str>> = value
        .as_array()
        .and_then(|items| items.iter().map(JsonValue::as_str).collect());

    let valid = tags.as_ref().is_some_and(|items| {
        !items.is_empty()
            && items.iter().all(|tag| !jsrt::string::trim(tag).is_empty())
            && items
                .iter()
                .enumerate()
                .all(|(idx, tag)| !items[..idx].contains(tag))
            && items.iter().any(|tag| names_scope(tag, scope))
    });

    if valid {
        Ok(value.clone())
    } else {
        Err(MemoryError::code(ErrorCode::UnsupportedScope))
    }
}

/// HTTP whitespace fetch strips from both ends of a header value.
fn http_trim(value: &str) -> &str {
    value.trim_matches(|ch| matches!(ch, ' ' | '\t' | '\n' | '\r'))
}

fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(ch)
}

/// `new Headers(record)` then `set("content-type", "application/json")`: names lower-cased and valid tokens, values
/// trimmed, Latin-1 and free of NUL/CR/LF, repeated names joined with ", ", sorted by name.
fn build_headers(extra: &[(String, String)]) -> Result<Vec<(String, String)>, MemoryError> {
    let mut headers: Vec<(String, String)> = Vec::new();

    for (raw_name, raw_value) in extra {
        if raw_name.is_empty() || !raw_name.chars().all(token_char) {
            return Err(MemoryError::code(ErrorCode::InvalidConfig));
        }

        let trimmed_value = http_trim(raw_value);
        let bad_char = trimmed_value
            .chars()
            .any(|ch| matches!(ch, '\0' | '\r' | '\n') || ch as u32 > 0xff);
        if bad_char {
            return Err(MemoryError::code(ErrorCode::InvalidConfig));
        }

        let lower_name = raw_name.to_ascii_lowercase();
        match headers.iter_mut().find(|(existing, _)| *existing == lower_name) {
            Some((_, joined)) => {
                joined.push_str(", ");
                joined.push_str(trimmed_value);
            }
            None => headers.push((lower_name, trimmed_value.to_string())),
        }
    }

    headers.retain(|(name, _)| name != "content-type");
    headers.push(("content-type".into(), "application/json".into()));
    headers.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(headers)
}

fn normalize_url_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut segments: Vec<&str> = Vec::new();

    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            normal => segments.push(normal),
        }
    }

    let mut normalized = format!("/{}", segments.join("/"));
    if trailing_slash && !normalized.ends_with('/') {
        normalized.push('/');
    }
    normalized
}

fn validate_hindsight_namespace(base_url: &str, bank_id: &str) -> Result<String, MemoryError> {
    let base = Url::parse(base_url).map_err(|_| MemoryError::code(ErrorCode::InvalidConfig))?;

    let invalid = !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some_and(|pass| !pass.is_empty())
        || base.query().is_some_and(|query| !query.is_empty())
        || base.fragment().is_some_and(|frag| !frag.is_empty());
    if invalid {
        return Err(MemoryError::code(ErrorCode::InvalidConfig));
    }

    let mut href = format!("{}{}", base.origin(), normalize_url_path(base.path()));
    if let Some(query) = base.query() {
        href.push('?');
        href.push_str(query);
    }
    if let Some(fragment) = base.fragment() {
        href.push('#');
        href.push_str(fragment);
    }

    if utf16::len(&href) > MAX_URL_UTF16_UNITS {
        return Err(MemoryError::code(ErrorCode::InvalidConfig));
    }

    let base_href = href.strip_suffix('/').unwrap_or(&href);
    let namespace = format!("{base_href}/v1/default/banks/{}", segment(bank_id)?);
    if utf16::len(&namespace) > MAX_URL_UTF16_UNITS {
        return Err(MemoryError::code(ErrorCode::InvalidConfig));
    }
    Ok(namespace)
}

fn build_scope_filters(options: &HindsightOptions) -> Result<JsonMap, MemoryError> {
    let mut filters = JsonMap::new();

    for (scope, tags) in &options.scope_tags {
        if !matches!(scope.as_str(), "session" | "project" | "global") {
            return Err(MemoryError::code(ErrorCode::UnsupportedScope));
        }
        filters.insert(scope.clone(), scope_tags(tags, scope)?);
    }

    Ok(filters)
}

fn map_transport_error(error: TransportError) -> MemoryError {
    MemoryError::code(match error {
        TransportError::Timeout => ErrorCode::Timeout,
        TransportError::Aborted => ErrorCode::Aborted,
        TransportError::TooLarge => ErrorCode::ResponseTooLarge,
        TransportError::Failed => ErrorCode::HttpError,
    })
}

fn code_text(error: MemoryError) -> String {
    error.code.to_string()
}

impl HindsightBackend {
    /// Validates the options like TS: INVALID_CONFIG for limits, URL, bank or headers; UNSUPPORTED_SCOPE for tags.
    pub fn new(options: HindsightOptions) -> Result<Self, MemoryError> {
        let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let max_bytes = options
            .max_response_bytes
            .unwrap_or(DEFAULT_MAX_RESPONSE_BYTES);

        let limits_valid = safe_integer_in(timeout_ms, 1.0, MAX_TIMEOUT_MS)
            && safe_integer_in(max_bytes, 1.0, MAX_RESPONSE_BYTES_LIMIT);
        if !limits_valid {
            return Err(MemoryError::code(ErrorCode::InvalidConfig));
        }

        let namespace = validate_hindsight_namespace(&options.base_url, &options.bank_id)?;
        let filters = build_scope_filters(&options)?;
        let headers = build_headers(&options.headers)?;
        let transport = match options.transport {
            Some(transport) => transport,
            None => Arc::new(
                ReqwestTransport::new()
                    .map_err(|_| MemoryError::code(ErrorCode::InvalidConfig))?,
            ),
        };

        Ok(Self {
            namespace,
            filters,
            headers,
            timeout: Duration::from_millis(timeout_ms as u64),
            max_bytes: max_bytes as usize,
            ensure_bank: options.ensure_bank,
            bank_ready: Mutex::new(false),
            transport,
        })
    }

    /// One request: `<namespace><path>`, the body as `JSON.stringify` writes it, the answer parsed as JSON.
    fn request(
        &self,
        path: &str,
        method: &str,
        body: Option<&JsonValue>,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        self.exchange(path, method, body, false, signal)
    }

    /// [`Self::request`]; with `missing_ok`, a 404 answer is `JsonValue::Null`.
    fn exchange(
        &self,
        path: &str,
        method: &str,
        body: Option<&JsonValue>,
        missing_ok: bool,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        let url = format!("{}{path}", self.namespace);
        if utf16::len(&url) > MAX_URL_UTF16_UNITS {
            return Err(MemoryError::code(ErrorCode::InvalidConfig));
        }
        if signal.is_aborted() {
            return Err(MemoryError::code(ErrorCode::Aborted));
        }

        let request = HttpRequest {
            method: method.into(),
            url,
            headers: self.headers.clone(),
            body: body.map(|payload| jsrt::json::stringify(payload).into_bytes()),
        };

        let response = self
            .transport
            .send(request, self.max_bytes, self.timeout, signal)
            .map_err(map_transport_error)?;

        if signal.is_aborted() {
            return Err(MemoryError::code(ErrorCode::Aborted));
        }
        if missing_ok && response.status == 404 {
            return Ok(JsonValue::Null);
        }
        if !(200..300).contains(&response.status) {
            return Err(MemoryError::code(ErrorCode::HttpError));
        }

        let text = String::from_utf8_lossy(&response.body);
        ultron_json::parse(&text).map_err(|_| MemoryError::code(ErrorCode::InvalidResponse))
    }

    fn call(
        &self,
        path: &str,
        method: &str,
        body: Option<&JsonValue>,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        self.call_with(path, method, body, false, signal)
    }

    fn call_with(
        &self,
        path: &str,
        method: &str,
        body: Option<&JsonValue>,
        missing_ok: bool,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        if self.ensure_bank {
            let mut ready = jsrt::sync::lock(&self.bank_ready);
            if !*ready {
                let empty_object = JsonValue::Object(JsonMap::new());
                self.request("", "PUT", Some(&empty_object), signal)?;
                *ready = true;
            }
        }

        self.exchange(path, method, body, missing_ok, signal)
    }

    /// `retain` with the error as a [`MemoryError`].
    pub fn retain_items(
        &self,
        request: &JsonValue,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        self.call("/memories", "POST", Some(request), signal)
    }

    /// One page of the bank's documents (`GET /documents?limit=&offset=`: `{items: [{id, ...}], total}`), for a
    /// one-time move to another backend.
    pub fn documents(
        &self,
        limit: u32,
        offset: u32,
        signal: &Signal,
    ) -> Result<JsonValue, MemoryError> {
        let path = format!("/documents?limit={limit}&offset={offset}");
        self.call(&path, "GET", None, signal)
    }

    fn document(
        &self,
        prefix: &str,
        item_id: &str,
        method: &str,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        let encoded = segment(item_id).map_err(code_text)?;
        let path = format!("/{prefix}/{encoded}");
        self.call(&path, method, None, signal).map_err(code_text)
    }
}

impl MemoryBackend for HindsightBackend {
    fn namespace(&self) -> String {
        self.namespace.clone()
    }

    fn scope_tags(&self) -> JsonMap {
        self.filters.clone()
    }

    fn recall(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        self.call("/memories/recall", "POST", Some(request), signal)
            .map_err(code_text)
    }

    fn retain(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        self.retain_items(request, signal).map_err(code_text)
    }

    fn get(&self, document_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        self.document("documents", document_id, "GET", signal)
    }

    fn delete(&self, document_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        self.document("documents", document_id, "DELETE", signal)
    }

    fn operation(&self, operation_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        self.document("operations", operation_id, "GET", signal)
    }

    fn unit(&self, unit_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        self.document("memories", unit_id, "GET", signal)
    }

    fn curate(
        &self,
        unit_id: &str,
        request: &JsonValue,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        let encoded = segment(unit_id).map_err(code_text)?;
        let path = format!("/memories/{encoded}");
        self.call(&path, "PATCH", Some(request), signal)
            .map_err(code_text)
    }

    fn reflect(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        self.call("/reflect", "POST", Some(request), signal)
            .map_err(code_text)
    }

    fn mental_model(&self, model_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        let encoded = segment(model_id).map_err(code_text)?;
        let path = format!("/mental-models/{encoded}");
        self.call_with(&path, "GET", None, true, signal)
            .map_err(code_text)
    }

    fn create_mental_model(
        &self,
        request: &JsonValue,
        signal: &Signal,
    ) -> Result<JsonValue, String> {
        self.call("/mental-models", "POST", Some(request), signal)
            .map_err(code_text)
    }
}
