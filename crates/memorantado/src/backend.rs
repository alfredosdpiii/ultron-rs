//! memorantado as a [`MemoryBackend`]: Ultron's Hindsight-shaped document calls mapped onto memorantado's REST API
//! (one project, scope tags kept exactly as Ultron sends them), plus claim curation.
//!
//! - recall: `POST /api/retrieve-context` with the tags (`any_strict` is `any`); memories come back as `world` facts
//!   whose `document_id` is the memory's key, episodes as `experience`. memorantado's scores are fused ranks, not
//!   comparable to Hindsight's, so `min_scores` is not applied.
//! - retain: a `replace` item is a keyed claim (`POST /api/semantic-memories`, the key replaces its current claim);
//!   an `append` item is an episode. Writes are synchronous: the answer is `{success, async: false}`. An item's
//!   `evidence` (`[{source: "repo://<path>", content, quote}]`) is snapshotted (`POST /api/file-snapshots`) and
//!   cited: the first quote by the write, the others by a confirmation each.
//! - A typed claim maps onto subject (its situation), predicate (its type) and kind; no object is sent, so claims
//!   never conflict by themselves (memorantado opens a conflict only for differing objects).
//! - get / delete / mental models are by key; `curate` invalidates; reflect is unsupported (memorantado has no
//!   model: dreaming writes the briefs a mental model would hold, as keyed claims read here).
//!
//! Errors are memory error codes only, as Hindsight's client: HTTP_ERROR for a non-2xx answer or no answer,
//! INVALID_RESPONSE for a body that is not JSON, TIMEOUT, ABORTED, RESPONSE_TOO_LARGE. An outage pauses the client:
//! after [`OUTAGE_PAUSE_AFTER`] calls in a row got no answer, calls fail at once (HTTP_ERROR) for [`OUTAGE_PAUSE`],
//! so a server that is down costs a session no timeouts.

use crate::json_ext::{JsonExt, empty_object, object, optional_str, optional_string, parse_bytes};
use blocking_http::{HttpRequest, ReqwestTransport, Transport, TransportError};
use kernel::Signal;
use kernel_apis::MemoryBackend;
use kernel_apis::memory::{ErrorCode, MemoryError, OUTAGE_PAUSE, OUTAGE_PAUSE_AFTER};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ultron_encoding::{Url, encode_query_pairs};
use ultron_json::{JsonMap, JsonValue};

/// Who writes the briefs read as mental models.
pub const BRIEF_WRITER: &str = "dreaming";

#[derive(Clone)]
pub struct MemorantadoOptions {
    /// The server, such as `http://127.0.0.1:3789` (the API is under `/api`).
    pub base_url: String,
    /// The memorantado project every call names.
    pub project: String,
    /// Scope ("session", "project", "global") → identity tags.
    pub scope_tags: JsonMap,
    /// Per request; default 5 s.
    pub timeout: Duration,
    /// Default 1 MiB.
    pub max_response_bytes: usize,
    /// The HTTP stack; `None`: [`ReqwestTransport`].
    pub transport: Option<Arc<dyn Transport>>,
}

impl MemorantadoOptions {
    pub fn new(base_url: impl Into<String>, project: impl Into<String>, scope_tags: JsonMap) -> Self {
        Self {
            base_url: base_url.into(),
            project: project.into(),
            scope_tags,
            timeout: Duration::from_secs(5),
            max_response_bytes: 1 << 20,
            transport: None,
        }
    }
}

#[derive(Default)]
struct Outage {
    misses: u32,
    until: Option<Instant>,
}

pub struct MemorantadoBackend {
    api: String,
    project: String,
    filters: JsonMap,
    timeout: Duration,
    max_bytes: usize,
    transport: Arc<dyn Transport>,
    outage: Mutex<Outage>,
}

fn code(error_code: ErrorCode) -> String {
    error_code.as_str().to_string()
}

/// A memorantado memory id from Ultron's string id (`UNKNOWN_MEMORY` for any other id, such as a Hindsight unit's).
fn memory_id(id: &str) -> Result<u64, String> {
    id.parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0)
        .ok_or_else(|| code(ErrorCode::UnknownMemory))
}

fn string_list(value: &JsonValue) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(JsonValue::as_str)
        .map(str::to_string)
        .collect()
}

/// A memorantado memory as a backend-neutral claim.
fn claim(memory: &JsonValue) -> JsonValue {
    let metadata = if memory.at("metadata").is_object() {
        memory.at("metadata").clone()
    } else {
        empty_object()
    };
    object([
        (
            "id",
            optional_string(memory.at("id").as_u64().map(|id| id.to_string())),
        ),
        ("key", memory.at("key").clone()),
        ("kind", memory.at("kind").clone()),
        ("text", memory.at("content").clone()),
        ("tags", memory.at("tags").clone()),
        ("metadata", metadata),
        ("status", memory.at("status").clone()),
        ("lastConfirmedAt", memory.at("lastConfirmedAt").clone()),
        ("createdAt", memory.at("createdAt").clone()),
    ])
}

/// `any_strict` and `any` are `any`, `all_strict` and `all` are `all`, `exact` is exact.
fn tags_match(value: &JsonValue) -> &'static str {
    match value.as_str() {
        Some("exact") => "exact",
        Some(text) if text.starts_with("all") => "all",
        _ => "any",
    }
}

fn valid_base_url(base: &Url) -> bool {
    matches!(base.scheme(), "http" | "https")
        && base.host_str().is_some()
        && base.username().is_empty()
        && base.password().is_none()
        && base.query().is_none()
        && base.fragment().is_none()
}

fn valid_scope_tags(scope: &str, tags: &JsonValue) -> bool {
    let valid_tag = |tag: &JsonValue| {
        tag.as_str()
            .is_some_and(|text| !text.is_empty() && !text.contains(char::is_whitespace))
    };
    matches!(scope, "session" | "project" | "global")
        && tags
            .as_array()
            .is_some_and(|list| !list.is_empty() && list.iter().all(valid_tag))
}

fn parse_scope_filters(scope_tags: &JsonMap) -> Result<JsonMap, MemoryError> {
    let mut filters = JsonMap::new();
    for (scope, tags) in scope_tags {
        if !valid_scope_tags(scope, tags) {
            return Err(MemoryError::code(ErrorCode::UnsupportedScope));
        }
        filters.insert(scope.clone(), tags.clone());
    }
    Ok(filters)
}

fn map_transport_error(error: TransportError) -> String {
    code(match error {
        TransportError::Timeout => ErrorCode::Timeout,
        TransportError::Aborted => ErrorCode::Aborted,
        TransportError::TooLarge => ErrorCode::ResponseTooLarge,
        TransportError::Failed => ErrorCode::HttpError,
    })
}

fn parse_response(
    status: u16,
    body: &[u8],
    missing_ok: bool,
    signal: &Signal,
) -> Result<Option<JsonValue>, String> {
    if signal.is_aborted() {
        return Err(code(ErrorCode::Aborted));
    }
    if missing_ok && status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(code(ErrorCode::HttpError));
    }
    parse_bytes(body)
        .map(Some)
        .ok_or_else(|| code(ErrorCode::InvalidResponse))
}

fn recall_body(request: &JsonValue, include_episodes: bool) -> JsonValue {
    let mut body = object([
        ("query", request.at("query").clone()),
        ("tags", request.at("tags").clone()),
        ("tagsMatch", tags_match(request.at("tags_match")).into()),
    ]);
    if let Some(budget) = request.at("max_tokens").as_u64() {
        body.set("tokenBudget", budget.into());
    }
    if let Some(paths) = request
        .at("file_paths")
        .as_array()
        .filter(|items| !items.is_empty())
    {
        body.set("filePaths", JsonValue::Array(paths.clone()));
    }
    if !include_episodes {
        body.set("includeEpisodes", JsonValue::Bool(false));
    }
    body
}

fn recall_memory_hit(hit: &JsonValue) -> Option<JsonValue> {
    let memory = hit.at("memory");
    if !memory.is_object() {
        return None;
    }
    let confirmed_at = memory
        .at("lastConfirmedAt")
        .as_str()
        .or_else(|| memory.at("updatedAt").as_str())
        .or_else(|| memory.at("createdAt").as_str());
    Some(object([
        (
            "id",
            optional_string(memory.at("id").as_u64().map(|id| id.to_string())),
        ),
        ("text", memory.at("content").clone()),
        ("tags", memory.at("tags").clone()),
        ("document_id", memory.at("key").clone()),
        ("metadata", memory.at("metadata").clone()),
        ("type", "world".into()),
        ("confirmedAt", optional_str(confirmed_at)),
    ]))
}

fn recall_episode_hit(hit: &JsonValue) -> Option<JsonValue> {
    let episode = hit.at("episode");
    if !episode.is_object() {
        return None;
    }
    Some(object([
        (
            "id",
            optional_string(episode.at("id").as_u64().map(|id| format!("episode-{id}"))),
        ),
        ("text", episode.at("content").clone()),
        ("tags", episode.at("tags").clone()),
        ("document_id", JsonValue::Null),
        ("metadata", episode.at("metadata").clone()),
        ("type", "experience".into()),
        ("confirmedAt", episode.at("createdAt").clone()),
    ]))
}

impl MemorantadoBackend {
    /// INVALID_CONFIG for a URL that is not plain http(s) or a blank project; UNSUPPORTED_SCOPE for bad scope tags.
    pub fn new(options: MemorantadoOptions) -> Result<Self, MemoryError> {
        let base = Url::parse(&options.base_url)
            .map_err(|_| MemoryError::code(ErrorCode::InvalidConfig))?;
        if !valid_base_url(&base)
            || jsrt::string::trim(&options.project).is_empty()
            || options.timeout.is_zero()
            || options.max_response_bytes == 0
        {
            return Err(MemoryError::code(ErrorCode::InvalidConfig));
        }
        let filters = parse_scope_filters(&options.scope_tags)?;
        let transport = match options.transport {
            Some(transport) => transport,
            None => {
                let client = ReqwestTransport::new()
                    .map_err(|_| MemoryError::code(ErrorCode::InvalidConfig))?;
                Arc::new(client)
            }
        };
        let href = base.to_string();
        Ok(Self {
            api: format!("{}/api", href.strip_suffix('/').unwrap_or(&href)),
            project: options.project,
            filters,
            timeout: options.timeout,
            max_bytes: options.max_response_bytes,
            transport,
            outage: Mutex::default(),
        })
    }

    /// The scope whose tags are exactly `tags`, if any.
    fn scope_of(&self, tags: &JsonValue) -> Option<&str> {
        let mut want = string_list(tags);
        want.sort();
        self.filters.iter().find_map(|(scope, have)| {
            let mut have = string_list(have);
            have.sort();
            (have == want).then_some(scope.as_str())
        })
    }

    fn check_outage(&self) -> Result<(), String> {
        let outage = jsrt::sync::lock(&self.outage);
        if outage.until.is_some_and(|until| Instant::now() < until) {
            return Err(code(ErrorCode::HttpError));
        }
        Ok(())
    }

    fn record_outage<T>(&self, sent: &Result<T, TransportError>) {
        let mut outage = jsrt::sync::lock(&self.outage);
        match sent {
            Err(TransportError::Failed | TransportError::Timeout) => {
                outage.misses += 1;
                if outage.misses >= OUTAGE_PAUSE_AFTER {
                    outage.misses = 0;
                    outage.until = Some(Instant::now() + OUTAGE_PAUSE);
                }
            }
            _ => *outage = Outage::default(),
        }
    }

    fn build_request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<JsonValue>,
    ) -> Result<HttpRequest, String> {
        let raw_url = format!("{}{path}", self.api);
        let mut url = Url::parse(&raw_url).map_err(|_| code(ErrorCode::InvalidConfig))?;
        let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(query.len() + 1);
        pairs.push(("project", &self.project));
        for (name, value) in query {
            pairs.push((*name, value.as_str()));
        }
        url.set_query(Some(&encode_query_pairs(&pairs)));
        let body = body.map(|mut payload| {
            payload.set("project", self.project.clone().into());
            payload.to_string().into_bytes()
        });
        Ok(HttpRequest {
            method: method.into(),
            url: url.to_string(),
            headers: vec![("content-type".into(), "application/json".into())],
            body,
        })
    }

    /// One call: `<api><path>?project=<project>&<query>`, a JSON body (with `project`) for POST; `Ok(None)` for a
    /// 404 when `missing_ok`.
    pub(crate) fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, String)],
        body: Option<JsonValue>,
        missing_ok: bool,
        signal: &Signal,
    ) -> Result<Option<JsonValue>, String> {
        if signal.is_aborted() {
            return Err(code(ErrorCode::Aborted));
        }
        self.check_outage()?;
        let request = self.build_request(method, path, query, body)?;
        let sent = self.transport.send(request, self.max_bytes, self.timeout, signal);
        self.record_outage(&sent);
        let response = sent.map_err(map_transport_error)?;
        parse_response(response.status, &response.body, missing_ok, signal)
    }

    fn post(&self, path: &str, body: JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        Ok(self
            .call("POST", path, &[], Some(body), false, signal)?
            .unwrap_or(JsonValue::Null))
    }

    /// The current memory of `key`, `None` when it has none.
    fn by_key(&self, key: &str, signal: &Signal) -> Result<Option<JsonValue>, String> {
        self.call(
            "GET",
            "/semantic-memories/by-key",
            &[("key", key.to_string())],
            None,
            true,
            signal,
        )
    }

    /// Snapshots each `{source, content, quote}` of `evidence`: `(episode id, quote)` per file.
    fn snapshots(
        &self,
        evidence: &JsonValue,
        tags: &JsonValue,
        signal: &Signal,
    ) -> Result<Vec<(u64, String)>, String> {
        let mut cited = Vec::new();
        for item in evidence.as_array().into_iter().flatten() {
            let source = item.at("source").as_str();
            let content = item.at("content").as_str();
            let (Some(source), Some(content)) = (source, content) else {
                return Err(code(ErrorCode::InvalidInput));
            };
            let mut body = object([("source", source.into()), ("content", content.into())]);
            if tags.is_array() {
                body.set("tags", tags.clone());
            }
            let answer = self.post("/file-snapshots", body, signal)?;
            let episode = answer
                .at("snapshot")
                .at("episodeId")
                .as_u64()
                .ok_or_else(|| code(ErrorCode::InvalidResponse))?;
            cited.push((episode, item.at("quote").as_str().unwrap_or_default().to_string()));
        }
        Ok(cited)
    }

    /// `body` citing `episode` with `quote`.
    fn cite(mut body: JsonValue, cited: Option<&(u64, String)>) -> JsonValue {
        if let Some((episode, quote)) = cited {
            body.set("sourceEpisodeId", (*episode).into());
            if !quote.is_empty() {
                body.set("quote", quote.clone().into());
            }
        }
        body
    }

    fn keep_episode(&self, item: &JsonValue, signal: &Signal) -> Result<(), String> {
        let payload = object([
            ("session", item.at("document_id").clone()),
            ("content", item.at("content").clone()),
            ("tags", item.at("tags").clone()),
            ("metadata", item.at("metadata").clone()),
            ("source", "ultron:auto".into()),
            ("extract", false.into()),
        ]);
        self.post("/episodes", payload, signal)?;
        Ok(())
    }

    /// A `replace` retain item as a keyed claim.
    fn keep_claim(&self, item: &JsonValue, signal: &Signal) -> Result<(), String> {
        let metadata = if item.at("metadata").is_object() {
            item.at("metadata").clone()
        } else {
            empty_object()
        };
        let typed = metadata.at("ultron_type").as_str();
        let kind = metadata
            .at("ultron_page")
            .as_str()
            .or(typed)
            .or(metadata.get("ultron_through").map(|_| "session_tail"))
            .unwrap_or("fact");
        let mut body = object([
            ("kind", kind.into()),
            (
                "subject",
                metadata.at("ultron_situation").as_str().unwrap_or("ultron").into(),
            ),
            ("predicate", typed.unwrap_or("states").into()),
            ("content", item.at("content").clone()),
            ("key", item.at("document_id").clone()),
            ("tags", item.at("tags").clone()),
            ("metadata", metadata),
        ]);
        if let Some(scope) = self.scope_of(item.at("tags")) {
            body.set("scope", scope.into());
        }
        let cited = self.snapshots(item.at("evidence"), item.at("tags"), signal)?;
        let kept = self.post("/semantic-memories", Self::cite(body, cited.first()), signal)?;
        let id = kept.at("id").as_u64().ok_or_else(|| code(ErrorCode::InvalidResponse))?;
        for extra in cited.iter().skip(1) {
            self.post(
                &format!("/semantic-memories/{id}/confirm"),
                Self::cite(empty_object(), Some(extra)),
                signal,
            )?;
        }
        Ok(())
    }
}

impl MemoryBackend for MemorantadoBackend {
    fn namespace(&self) -> String {
        format!("{}#{}", self.api, self.project)
    }

    fn scope_tags(&self) -> JsonMap {
        self.filters.clone()
    }

    fn supports(&self, call: &str) -> bool {
        matches!(call, "recall" | "retain" | "get" | "delete" | "fileEvidence" | "claims")
    }

    fn recall(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let wanted = |kind: &str| {
            request
                .at("types")
                .as_array()
                .is_none_or(|types| types.iter().any(|entry| entry.as_str() == Some(kind)))
        };
        let body = recall_body(request, wanted("experience"));
        let answer = self.post("/retrieve-context", body, signal)?;
        if !answer.is_object() {
            return Err(code(ErrorCode::InvalidResponse));
        }
        let mut results = Vec::new();
        if wanted("world") {
            let memories = answer.at("memories").as_array().into_iter().flatten();
            results.extend(memories.filter_map(recall_memory_hit));
        }
        if wanted("experience") {
            let episodes = answer.at("episodes").as_array().into_iter().flatten();
            results.extend(episodes.filter_map(recall_episode_hit));
        }
        Ok(object([("results", JsonValue::Array(results))]))
    }

    fn retain(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let items = request
            .at("items")
            .as_array()
            .filter(|items| !items.is_empty())
            .ok_or_else(|| code(ErrorCode::InvalidInput))?;
        for item in items {
            if item.at("update_mode").as_str() == Some("append") {
                self.keep_episode(item, signal)?;
            } else {
                self.keep_claim(item, signal)?;
            }
        }
        Ok(object([("success", true.into()), ("async", false.into())]))
    }

    fn get(&self, document_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        let memory = self
            .by_key(document_id, signal)?
            .ok_or_else(|| code(ErrorCode::HttpError))?;
        Ok(object([
            ("id", document_id.into()),
            ("original_text", memory.at("content").clone()),
            ("tags", memory.at("tags").clone()),
            ("document_metadata", memory.at("metadata").clone()),
        ]))
    }

    fn delete(&self, document_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        let deleted = match self.by_key(document_id, signal)? {
            Some(memory) => {
                let id = memory
                    .at("id")
                    .as_u64()
                    .ok_or_else(|| code(ErrorCode::InvalidResponse))?;
                let path = format!("/semantic-memories/{id}");
                let answer = self.call("DELETE", &path, &[], None, false, signal)?;
                usize::from(answer.is_some_and(|reply| reply.at("deleted").as_bool() == Some(true)))
            }
            None => 0,
        };
        Ok(object([
            ("success", true.into()),
            ("document_id", document_id.into()),
            ("memory_units_deleted", deleted.into()),
        ]))
    }

    fn operation(&self, _operation_id: &str, _signal: &Signal) -> Result<JsonValue, String> {
        Err(code(ErrorCode::UnsupportedApi))
    }

    fn unit(&self, unit_id: &str, signal: &Signal) -> Result<JsonValue, String> {
        let id = memory_id(unit_id)?;
        let memory = self
            .call("GET", &format!("/semantic-memories/{id}"), &[], None, false, signal)?
            .unwrap_or(JsonValue::Null);
        Ok(object([
            ("id", unit_id.into()),
            ("text", memory.at("content").clone()),
            ("tags", memory.at("tags").clone()),
            ("type", "world".into()),
            ("document_id", memory.at("key").clone()),
            ("state", memory.at("status").clone()),
        ]))
    }

    fn curate(&self, unit_id: &str, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        if request.at("state").as_str() != Some("invalidated") {
            return Err(code(ErrorCode::UnsupportedApi));
        }
        let id = memory_id(unit_id)?;
        let mut body = empty_object();
        if let Some(reason) = request.at("reason").as_str() {
            body.set("reason", reason.into());
        }
        self.post(&format!("/semantic-memories/{id}/invalidate"), body, signal)
            .map(|memory| claim(&memory))
    }

    fn mental_model(&self, id: &str, signal: &Signal) -> Result<JsonValue, String> {
        Ok(match self.by_key(id, signal)? {
            Some(memory) => object([
                ("id", id.into()),
                ("content", memory.at("content").clone()),
                ("last_refreshed_at", memory.at("updatedAt").clone()),
                ("writer", BRIEF_WRITER.into()),
            ]),
            None => JsonValue::Null,
        })
    }

    /// Nothing to create: dreaming writes the brief (as the keyed claim [`Self::mental_model`] reads).
    fn create_mental_model(&self, _request: &JsonValue, _signal: &Signal) -> Result<JsonValue, String> {
        Ok(empty_object())
    }

    fn list(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let tags = string_list(request.at("tags"));
        if tags.is_empty() {
            return Err(code(ErrorCode::UnsupportedScope));
        }
        let mut query = vec![
            ("tags", tags.join(",")),
            ("tagsMatch", tags_match(request.at("tagsMatch")).to_string()),
        ];
        for name in ["status", "confirmedBefore", "sort"] {
            if let Some(value) = request.at(name).as_str() {
                query.push((name, value.to_string()));
            }
        }
        if let Some(limit) = request.at("limit").as_u64() {
            query.push(("limit", limit.to_string()));
        }
        let answer = self
            .call("GET", "/semantic-memories", &query, None, false, signal)?
            .unwrap_or(JsonValue::Null);
        let memories = answer.as_array().ok_or_else(|| code(ErrorCode::InvalidResponse))?;
        Ok(object([(
            "claims",
            JsonValue::Array(memories.iter().map(claim).collect()),
        )]))
    }

    fn confirm(&self, id: &str, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let id = memory_id(id)?;
        let cited = self.snapshots(request.at("evidence"), request.at("tags"), signal)?;
        self.post(
            &format!("/semantic-memories/{id}/confirm"),
            Self::cite(empty_object(), cited.first()),
            signal,
        )
        .map(|memory| claim(&memory))
    }

    fn supersede(&self, id: &str, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let id = memory_id(id)?;
        let cited = self.snapshots(request.at("evidence"), request.at("tags"), signal)?;
        let body = object([
            ("content", request.at("text").clone()),
            ("metadata", request.at("metadata").clone()),
        ]);
        self.post(
            &format!("/semantic-memories/{id}/supersede"),
            Self::cite(body, cited.first()),
            signal,
        )
        .map(|memory| claim(&memory))
    }

    fn conflict(&self, request: &JsonValue, signal: &Signal) -> Result<JsonValue, String> {
        let first = request.at("id").as_str();
        let second = request.at("conflictingId").as_str();
        let (Some(first), Some(second)) = (first, second) else {
            return Err(code(ErrorCode::InvalidInput));
        };
        self.post(
            "/memory-conflicts",
            object([
                ("memoryId", memory_id(first)?.into()),
                ("conflictingId", memory_id(second)?.into()),
                ("reason", request.at("reason").clone()),
            ]),
            signal,
        )
    }
}
