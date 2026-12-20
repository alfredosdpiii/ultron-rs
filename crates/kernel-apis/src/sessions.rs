//! `sessions.list` / `sessions.search` / `sessions.read` (`sessions` of sessions_api.py): the stored sessions of
//! this project, or of every project, listed, grepped and read read-only through [`session_journal::search`]. A
//! finding cites its turns as a span, `session://<id>#<from>..<to>`, which `sessions.read` reads back.

use crate::util::Clock;
use crate::{ApiModule, Request};
use session_journal::search::{
    self, Branch, EntryText, Matcher, Query, ReadQuery, SpanRef,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue};

const DEFAULT_LIMIT: usize = 50;
/// The most hits a search returns.
const MAX_LIMIT: usize = 1000;
const DEFAULT_PER_SESSION: usize = 10;
const DEFAULT_SNIPPET: usize = 300;
const DEFAULT_READ_LIMIT: usize = 200;
const DEFAULT_TOOL_CHARS: usize = 2000;
/// `cwd="all"`: every project's sessions.
const ALL: &str = "all";

pub struct SessionsModule {
    /// Where sessions are stored, searched in order (the first holding an id wins).
    roots: Vec<PathBuf>,
    /// This session: `sessions.read` reads it by default, and listings mark it.
    session_id: String,
    /// This session's cwd, the default scope.
    cwd: String,
    now: Clock,
    /// Session files larger than this are listed without reading them and not searched.
    max_bytes: u64,
    /// Optional local pure-Rust L0/L1/L2 memory-log store for BM25 search and `memory://` span reads.
    memory_log: Option<Arc<Mutex<memory_log::MemoryStore>>>,
}

impl SessionsModule {
    pub fn new(roots: Vec<PathBuf>, session_id: &str, cwd: &str, now: Clock) -> Self {
        let mut unique: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !unique.contains(&root) {
                unique.push(root);
            }
        }
        Self {
            roots: unique,
            session_id: session_id.into(),
            cwd: cwd.into(),
            now,
            max_bytes: search::MAX_SEARCH_BYTES,
            memory_log: None,
        }
    }

    /// Attaches a shared `memory-log` store so `sessions.search` / `sessions.read` can query L1/L2 history.
    pub fn with_memory_log(mut self, store: Arc<Mutex<memory_log::MemoryStore>>) -> Self {
        self.memory_log = Some(store);
        self
    }

    /// The largest session file read (default [`search::MAX_SEARCH_BYTES`]).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// `cwd`: absent for this session's cwd, "all" for every cwd, else an absolute path.
    fn scope(&self, payload: &JsonMap) -> Result<Option<String>, String> {
        match payload.get("cwd") {
            None | Some(JsonValue::Null) => Ok(Some(self.cwd.clone())),
            Some(JsonValue::String(cwd)) if cwd == ALL => Ok(None),
            Some(JsonValue::String(cwd)) if cwd.starts_with('/') => Ok(Some(cwd.clone())),
            _ => Err("sessions cwd must be an absolute path or \"all\"".into()),
        }
    }

    fn since(&self, payload: &JsonMap) -> Result<Option<f64>, String> {
        match payload.get("days") {
            None | Some(JsonValue::Null) => Ok(None),
            Some(days) => match days.as_f64() {
                Some(days) if days > 0.0 => {
                    Ok(Some((self.now)() as f64 - days * 86_400_000.0))
                }
                _ => Err("sessions days must be a positive number".into()),
            },
        }
    }

    fn list(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        let limit = count(payload, "limit", DEFAULT_LIMIT, 1)?.min(MAX_LIMIT);
        let sessions: Vec<JsonValue> = search::list(
            &self.roots,
            self.scope(payload)?.as_deref(),
            self.since(payload)?,
        )
        .into_iter()
        .take(limit)
        .map(|metadata| {
            let skipped = search::over_bound(&metadata, self.max_bytes).is_some();
            let listing =
                (!skipped).then(|| session_journal::names::listing(metadata.clone()));
            let m = &metadata;
            json!({
                "id": m.id,
                "cwd": m.cwd,
                "path": m.path.display().to_string(),
                "created": m.created_at,
                "modified": m.modified_at as i64,
                "parent": m.parent_session_id,
                "name": listing.as_ref().map(|l| &l.name),
                "first_message": listing.as_ref().map(|l| &l.first_message),
                "messages": listing.as_ref().map(|l| l.message_count),
                "current": m.id == self.session_id,
            })
        })
        .collect();
        Ok(json!({"sessions": sessions, "current": self.session_id}))
    }

    fn build_query(&self, payload: &JsonMap) -> Result<Query, String> {
        let matcher = parse_matcher(payload)?;
        let (limit, per_session, snippet) = parse_search_limits(payload)?;
        Ok(Query {
            matcher,
            cwd: self.scope(payload)?,
            sessions: strings(payload.get("sessions"), "sessions")?,
            since_ms: self.since(payload)?,
            branch: branch(payload)?,
            roles: strings(payload.get("roles"), "roles")?,
            limit,
            per_session,
            snippet,
            max_bytes: self.max_bytes,
        })
    }

    fn search(
        &self,
        payload: &JsonMap,
        request: &Request<'_>,
    ) -> Result<JsonValue, String> {
        let query = self.build_query(payload)?;
        let found = search::grep(&self.roots, &query, &|| request.signal.is_aborted());
        let mut hits = Vec::with_capacity(found.hits.len());
        for hit in found.hits {
            hits.push(json!({
                "session": hit.session,
                "cwd": hit.cwd,
                "entry": hit.entry,
                "seq": hit.seq,
                "timestamp": hit.timestamp,
                "role": hit.role,
                "tool": hit.tool,
                "snippet": hit.snippet,
                "matches": hit.matches,
                "span": hit.span.to_string(),
            }));
        }
        if query.cwd.is_none() || !query.sessions.is_empty() {
            self.append_memory_log_hits(payload, &query, &mut hits);
        }
        hits.truncate(query.limit);
        Ok(json!({
            "hits": hits,
            "searched": found.searched,
            "truncated": found.truncated,
            "errors": found.errors,
            "current": self.session_id,
        }))
    }

    fn append_memory_log_hits(
        &self,
        payload: &JsonMap,
        query: &Query,
        hits: &mut Vec<JsonValue>,
    ) {
        let Some(store_handle) = &self.memory_log else {
            return;
        };
        let search_text = memory_log_query_text(payload);
        if search_text.is_empty() {
            return;
        }
        let mut store = jsrt::sync::lock(store_handle);
        if store.ensure_indexed().is_err() {
            return;
        }
        let target = (query.sessions.len() == 1).then(|| query.sessions[0].as_str());
        for hit in store.sessions_search(&search_text, target, query.limit) {
            if !query.roles.is_empty() && !query.roles.iter().any(|role| role == &hit.role)
            {
                continue;
            }
            if query
                .since_ms
                .is_some_and(|min_ms| (hit.ts_ms as f64) < min_ms)
            {
                continue;
            }
            hits.push(json!({
                "session": hit.session_id,
                "cwd": JsonValue::Null,
                "entry": hit.seq.to_string(),
                "seq": hit.seq,
                "timestamp": jsrt::date::iso_string(hit.ts_ms),
                "role": hit.role,
                "tool": JsonValue::Null,
                "snippet": hit.snippet,
                "matches": 1,
                "score": hit.score,
                "span": format!("memory://{}#{}..{}", hit.session_id, hit.seq, hit.seq),
            }));
        }
    }

    fn parse_span(&self, payload: &JsonMap) -> Result<SpanRef, String> {
        let Some(span) = optional_text(payload, "span")? else {
            return Ok(SpanRef {
                session: optional_text(payload, "session")?
                    .unwrap_or_else(|| self.session_id.clone()),
                from: optional_text(payload, "from_entry")?,
                to: optional_text(payload, "to_entry")?,
            });
        };

        let has_bounds = ["session", "from_entry", "to_entry"]
            .iter()
            .any(|k| payload.contains_key(k));
        if has_bounds {
            return Err(
                "sessions.read takes a span or session/from_entry/to_entry, not both".into(),
            );
        }

        SpanRef::parse(&span)
    }

    fn build_read_query(&self, payload: &JsonMap) -> Result<ReadQuery, String> {
        let span = self.parse_span(payload)?;
        let lane = match branch(payload)? {
            Branch::Lane(lane) => lane,
            Branch::All => {
                return Err(
                    "sessions.read reads one branch: a lane name, not \"all\"".into()
                );
            }
        };
        Ok(ReadQuery {
            span,
            lane,
            around: count(payload, "around", 0, 0)?,
            limit: count(payload, "limit", DEFAULT_READ_LIMIT, 1)?,
            tool_chars: count(payload, "tool_chars", DEFAULT_TOOL_CHARS, 1)?,
        })
    }

    fn read(&self, payload: &JsonMap) -> Result<JsonValue, String> {
        if let Some(span) = optional_text(payload, "span")?
            && let Some(rest) = span.strip_prefix("memory://")
        {
            return self.read_memory_log_span(rest, payload);
        }
        let query = self.build_read_query(payload)?;
        let read = match search::read(&self.roots, &query) {
            Ok(read) => read,
            Err(err) => {
                if let Some(result) =
                    self.try_read_memory_log_session(&query.span, payload)?
                {
                    return Ok(result);
                }
                return Err(err);
            }
        };
        let m = &read.metadata;
        Ok(json!({
            "session": {
                "id": m.id,
                "cwd": m.cwd,
                "path": m.path.display().to_string(),
                "created": m.created_at,
                "modified": m.modified_at as i64,
                "parent": m.parent_session_id,
                "name": read.name,
                "current": m.id == self.session_id,
            },
            "span": read.span.to_string(),
            "entries": read.entries.iter().map(entry).collect::<Vec<_>>(),
            "truncated": read.truncated,
        }))
    }

    fn read_memory_log_span(
        &self,
        rest: &str,
        payload: &JsonMap,
    ) -> Result<JsonValue, String> {
        let (session_id, range) = rest.split_once('#').unwrap_or((rest, ""));
        let (from_seq, to_seq) = parse_seq_range(range, payload)?;
        self.read_memory_log_window(session_id, from_seq, to_seq)
    }

    fn try_read_memory_log_session(
        &self,
        span: &SpanRef,
        payload: &JsonMap,
    ) -> Result<Option<JsonValue>, String> {
        let Some(store_handle) = &self.memory_log else {
            return Ok(None);
        };
        let has = jsrt::sync::lock(store_handle)
            .has_session(&span.session)
            .unwrap_or(false);
        if !has {
            return Ok(None);
        }
        let from_seq = span
            .from
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let limit = count(payload, "limit", DEFAULT_READ_LIMIT, 1)? as u64;
        let to_seq = span
            .to
            .as_deref()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or_else(|| from_seq.saturating_add(limit.saturating_sub(1)));
        self.read_memory_log_window(&span.session, from_seq, to_seq)
            .map(Some)
    }

    fn read_memory_log_window(
        &self,
        session_id: &str,
        from_seq: u64,
        to_seq: u64,
    ) -> Result<JsonValue, String> {
        let store_handle = self
            .memory_log
            .as_ref()
            .ok_or_else(|| "memory-log store is not enabled".to_string())?;
        let store = jsrt::sync::lock(store_handle);
        let events = store
            .sessions_read(session_id, from_seq, to_seq)
            .map_err(|err| err.to_string())?;
        let mut entries = Vec::with_capacity(events.len());
        for ev in &events {
            let tool = ev.meta.get("tool").cloned().unwrap_or(JsonValue::Null);
            entries.push(json!({
                "id": ev.seq.to_string(),
                "seq": ev.seq,
                "timestamp": jsrt::date::iso_string(ev.ts_ms),
                "type": ev.kind,
                "role": ev.role,
                "tool": tool,
                "text": ev.text,
            }));
        }

        let created = entries
            .first()
            .and_then(|e| e.get("timestamp"))
            .cloned()
            .unwrap_or(JsonValue::Null);

        Ok(json!({
            "session": {
                "id": session_id,
                "cwd": JsonValue::Null,
                "path": format!("memory://{session_id}"),
                "created": created,
                "modified": JsonValue::Null,
                "parent": JsonValue::Null,
                "name": JsonValue::Null,
                "current": false,
            },
            "span": format!("memory://{session_id}#{from_seq}..{to_seq}"),
            "entries": entries,
            "truncated": false,
        }))
    }
}

fn memory_log_query_text(payload: &JsonMap) -> String {
    if let Some(pattern) = payload.get("pattern").and_then(JsonValue::as_str) {
        return pattern.trim().to_string();
    }
    payload
        .get("terms")
        .and_then(JsonValue::as_array)
        .map_or_else(Default::default, |items| {
            items
                .iter()
                .filter_map(JsonValue::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
}

fn parse_seq_range(range: &str, payload: &JsonMap) -> Result<(u64, u64), String> {
    let around = count(payload, "around", 0, 0)? as u64;
    let limit = count(payload, "limit", DEFAULT_READ_LIMIT, 1)? as u64;
    if range.is_empty() {
        return Ok((0, limit.saturating_sub(1)));
    }
    let (left, right) = range.split_once("..").unwrap_or((range, range));
    let from = left
        .parse::<u64>()
        .map_err(|_| format!("invalid memory span range {range:?}"))?;
    let to = right
        .parse::<u64>()
        .map_err(|_| format!("invalid memory span range {range:?}"))?;
    Ok((from.saturating_sub(around), to.saturating_add(around)))
}

fn parse_matcher(payload: &JsonMap) -> Result<Matcher, String> {
    let ignore_case = match payload.get("ignore_case") {
        None => true,
        Some(JsonValue::Bool(yes)) => *yes,
        _ => return Err("sessions.search ignore_case must be True or False".into()),
    };
    match (payload.get("pattern"), payload.get("terms")) {
        (Some(JsonValue::String(pattern)), None) if !pattern.is_empty() => {
            Matcher::pattern(pattern, ignore_case)
        }
        (None, Some(terms)) => Matcher::terms(&strings(Some(terms), "terms")?),
        _ => Err("sessions.search takes a pattern or terms".into()),
    }
}

fn parse_search_limits(payload: &JsonMap) -> Result<(usize, usize, usize), String> {
    let limit = count(payload, "limit", DEFAULT_LIMIT, 1)?.min(MAX_LIMIT);
    let per_session = count(payload, "per_session", DEFAULT_PER_SESSION, 1)?.min(MAX_LIMIT);
    let snippet = count(payload, "snippet", DEFAULT_SNIPPET, 1)?;
    Ok((limit, per_session, snippet))
}

fn optional_text(payload: &JsonMap, key: &str) -> Result<Option<String>, String> {
    match payload.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::String(text)) if !text.is_empty() => Ok(Some(text.clone())),
        _ => Err(format!("sessions.read {key} must be a nonempty string")),
    }
}

fn entry(text: &EntryText) -> JsonValue {
    json!({
        "id": text.id,
        "seq": text.seq,
        "timestamp": text.timestamp,
        "type": text.kind,
        "role": text.role,
        "tool": text.tool,
        "text": text.text,
    })
}

/// An integer field of at least `min`, else `default`.
fn count(payload: &JsonMap, key: &str, default: usize, min: u64) -> Result<usize, String> {
    match payload.get(key) {
        None | Some(JsonValue::Null) => Ok(default),
        Some(value) => match value.as_u64() {
            Some(n) if n >= min => Ok(n as usize),
            _ => Err(format!(
                "sessions {key} must be an integer of at least {min}"
            )),
        },
    }
}

fn strings(value: Option<&JsonValue>, name: &str) -> Result<Vec<String>, String> {
    match value {
        None | Some(JsonValue::Null) => Ok(Vec::new()),
        Some(JsonValue::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| format!("sessions {name} must be nonempty strings"))
            })
            .collect(),
        _ => Err(format!("sessions {name} must be a list of strings")),
    }
}

/// `branch`: a lane's branch (default `main`), or "all" for every entry.
fn branch(payload: &JsonMap) -> Result<Branch, String> {
    match payload.get("branch") {
        None | Some(JsonValue::Null) => Ok(Branch::Lane(search::MAIN_LANE.into())),
        Some(JsonValue::String(all)) if all == ALL => Ok(Branch::All),
        Some(JsonValue::String(lane)) if !lane.is_empty() => Ok(Branch::Lane(lane.clone())),
        _ => Err("sessions branch must be a lane name or \"all\"".into()),
    }
}

impl ApiModule for SessionsModule {
    fn prefixes(&self) -> &[&str] {
        &["sessions."]
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        let payload = request.payload;
        if kernel::ops::find(request.kind).is_none() {
            return Err(kernel::ops::not_wired(request.kind));
        }
        kernel::ops::fields(request.kind, payload)?;
        match request.kind {
            "sessions.list" => self.list(payload),
            "sessions.search" => self.search(payload, request),
            "sessions.read" => self.read(payload),
            other => Err(kernel::ops::not_wired(other)),
        }
    }
}
