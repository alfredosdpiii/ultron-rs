//! An in-process memorantado (the REST endpoints Ultron's client calls, as memorantado-revive answers them): keyed
//! claims with supersession, tags with `any`/`all`/`exact` filters, curation, conflicts, episodes and file snapshots.
//! It is the client's [`Transport`] (every request captured), or a loopback HTTP server ([`FakeMemorantado::serve`])
//! for a process that builds its own client. Shared by the memorantado, acceptance and cli tests (`#[path]`).

#![allow(dead_code, reason = "shared test helper used across integration test binaries")]

use kernel::Signal;
use memorantado::{HttpRequest, HttpResponse, Transport, TransportError};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use ultron_json::{JsonMap, JsonValue};

static NULL: JsonValue = JsonValue::Null;

fn at<'a>(value: &'a JsonValue, key: &str) -> &'a JsonValue {
    value.get(key).unwrap_or(&NULL)
}

fn set_field(value: &mut JsonValue, key: &str, field_value: JsonValue) {
    if let Some(map) = value.as_object_mut() {
        map.insert(key.to_string(), field_value);
    }
}

fn json_obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let mut map = JsonMap::new();
    for (key, value) in entries {
        map.insert(key.to_string(), value);
    }
    JsonValue::Object(map)
}

fn error_json(code: &str) -> JsonValue {
    json_obj([("error", code.into())])
}

#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    pub method: String,
    /// The path under `/api`, without the query.
    pub path: String,
    pub query: JsonMap,
    pub body: Option<JsonValue>,
}

#[derive(Default)]
pub struct State {
    pub captured: Vec<Captured>,
    pub memories: Vec<JsonValue>,
    pub episodes: Vec<JsonValue>,
    /// `{source, contentHash, episodeId}`.
    pub snapshots: Vec<JsonValue>,
    pub conflicts: Vec<JsonValue>,
    /// Request prefixes ("POST /semantic-memories") answered 503 once each.
    pub fail_next: Vec<String>,
    /// No answer at all (the transport fails), as a server that is down.
    pub down: bool,
    /// The server's clock, ms since the epoch.
    pub now: i64,
    next_id: u64,
}

#[derive(Clone)]
pub struct FakeMemorantado {
    pub state: Arc<Mutex<State>>,
}

/// 2026-11-01T00:00:00Z.
pub const EPOCH: i64 = 1_793_491_200_000;

fn strings(value: &JsonValue) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(JsonValue::as_str)
        .map(str::to_string)
        .collect()
}

/// memorantado's tag filter: an untagged item never matches.
fn tags_match(have: &JsonValue, want: &[String], mode: &str) -> bool {
    let have = strings(have);
    if want.is_empty() {
        return true;
    }
    if have.is_empty() {
        return false;
    }
    match mode {
        "all" => want.iter().all(|tag| have.contains(tag)),
        "exact" => have.len() == want.len() && want.iter().all(|tag| have.contains(tag)),
        _ => want.iter().any(|tag| have.contains(tag)),
    }
}

/// `application/x-www-form-urlencoded` decoding of one query component.
fn form_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < bytes.len() {
        match bytes[idx] {
            b'+' => out.push(b' '),
            b'%' => match u8::from_str_radix(text.get(idx + 1..idx + 3).unwrap_or("zz"), 16) {
                Ok(byte) => {
                    out.push(byte);
                    idx += 2;
                }
                Err(_) => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 3)
        .map(str::to_string)
        .collect()
}

fn query_str(query: &JsonMap, name: &str) -> String {
    query
        .get(name)
        .and_then(JsonValue::as_str)
        .unwrap_or("")
        .to_string()
}

fn confirmed_key(memory: &JsonValue) -> String {
    at(memory, "lastConfirmedAt")
        .as_str()
        .or_else(|| at(memory, "createdAt").as_str())
        .unwrap_or("")
        .to_string()
}

fn is_active_key(memory: &JsonValue, key: &str) -> bool {
    at(memory, "key").as_str() == Some(key) && at(memory, "status").as_str() == Some("active")
}

fn memory_hit(memory: &JsonValue) -> JsonValue {
    json_obj([
        ("type", "memory".into()),
        ("id", at(memory, "id").clone()),
        ("score", 0.5_f64.into()),
        ("memory", memory.clone()),
    ])
}

fn episode_hit(episode: &JsonValue) -> JsonValue {
    json_obj([
        ("type", "episode".into()),
        ("id", at(episode, "id").clone()),
        ("score", 0.4_f64.into()),
        ("episode", episode.clone()),
    ])
}

fn ok_or_not_found(found: Option<&JsonValue>) -> (u16, JsonValue) {
    match found {
        Some(memory) => (200, memory.clone()),
        None => (404, error_json("not_found")),
    }
}

fn read_content_length(reader: &mut BufReader<std::net::TcpStream>) -> usize {
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            return length;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
}

impl Default for FakeMemorantado {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeMemorantado {
    pub fn new() -> Self {
        FakeMemorantado {
            state: Arc::new(Mutex::new(State {
                now: EPOCH,
                ..State::default()
            })),
        }
    }

    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn captured(&self) -> Vec<Captured> {
        self.lock().captured.clone()
    }

    pub fn calls(&self, method: &str, path: &str) -> usize {
        self.captured()
            .iter()
            .filter(|call| call.method == method && call.path == path)
            .count()
    }

    /// The memory with `key` that is active.
    pub fn active(&self, key: &str) -> Option<JsonValue> {
        self.lock()
            .memories
            .iter()
            .find(|memory| is_active_key(memory, key))
            .cloned()
    }

    /// Adds a memory as stored long ago (for dreaming): `fields` over defaults; its id.
    pub fn seed(&self, fields: JsonValue) -> u64 {
        let mut state = self.lock();
        state.next_id += 1;
        let id = state.next_id;
        let timestamp = jsrt::date::iso_string(state.now);
        let mut memory = json_obj([
            ("id", id.into()),
            ("project", "ultron".into()),
            ("scope", "project".into()),
            ("kind", "fact".into()),
            ("subject", "ultron".into()),
            ("predicate", "states".into()),
            ("object", JsonValue::Null),
            ("content", "".into()),
            ("confidence", 0.7_f64.into()),
            ("importance", 0.5_f64.into()),
            ("status", "active".into()),
            ("validFrom", JsonValue::Null),
            ("validTo", JsonValue::Null),
            ("lastConfirmedAt", JsonValue::Null),
            ("supersedesId", JsonValue::Null),
            ("metadata", JsonValue::Object(JsonMap::new())),
            ("tags", JsonValue::Array(Vec::new())),
            ("key", JsonValue::Null),
            ("lifecycleStatus", "active".into()),
            ("createdAt", timestamp.clone().into()),
            ("updatedAt", timestamp.into()),
            ("evidence", JsonValue::Array(Vec::new())),
        ]);
        for (name, value) in fields.as_object().into_iter().flatten() {
            set_field(&mut memory, name, value.clone());
        }
        state.memories.push(memory);
        id
    }

    fn insert(state: &mut State, body: &JsonValue, supersedes: Option<u64>) -> JsonValue {
        state.next_id += 1;
        let timestamp = jsrt::date::iso_string(state.now);
        let metadata = if at(body, "metadata").is_object() {
            at(body, "metadata").clone()
        } else {
            JsonValue::Null
        };
        let tags = if at(body, "tags").is_array() {
            at(body, "tags").clone()
        } else {
            JsonValue::Array(Vec::new())
        };
        let supersedes_val = supersedes.map_or(JsonValue::Null, JsonValue::from);

        let memory = json_obj([
            ("id", state.next_id.into()),
            ("project", at(body, "project").clone()),
            ("scope", at(body, "scope").as_str().unwrap_or("project").into()),
            ("kind", at(body, "kind").as_str().unwrap_or("fact").into()),
            ("subject", at(body, "subject").clone()),
            ("predicate", at(body, "predicate").as_str().unwrap_or("states").into()),
            ("object", at(body, "object").clone()),
            ("content", at(body, "content").clone()),
            ("confidence", 0.7_f64.into()),
            ("importance", 0.5_f64.into()),
            ("status", "active".into()),
            ("validFrom", JsonValue::Null),
            ("validTo", JsonValue::Null),
            ("lastConfirmedAt", JsonValue::Null),
            ("supersedesId", supersedes_val),
            ("metadata", metadata),
            ("tags", tags),
            ("key", at(body, "key").clone()),
            ("lifecycleStatus", "active".into()),
            ("createdAt", timestamp.clone().into()),
            ("updatedAt", timestamp.into()),
            ("evidence", Self::evidence(body)),
        ]);
        state.memories.push(memory.clone());
        memory
    }

    fn evidence(body: &JsonValue) -> JsonValue {
        match at(body, "sourceEpisodeId").as_u64() {
            Some(episode) => JsonValue::Array(vec![json_obj([
                ("episodeId", episode.into()),
                ("quote", at(body, "quote").clone()),
            ])]),
            None => JsonValue::Array(Vec::new()),
        }
    }

    fn find(state: &mut State, id: u64) -> Option<&mut JsonValue> {
        state.memories.iter_mut().find(|memory| at(memory, "id").as_u64() == Some(id))
    }

    fn supersede(state: &mut State, id: u64, body: &JsonValue) -> (u16, JsonValue) {
        let Some(old) = Self::find(state, id).cloned() else {
            return (404, error_json("not_found"));
        };
        if at(&old, "status").as_str() != Some("active") {
            return (409, error_json("conflict"));
        }
        if let Some(memory) = Self::find(state, id) {
            set_field(memory, "status", "superseded".into());
        }
        let mut claim = body.clone();
        for inherited in ["tags", "key", "kind", "scope", "subject", "predicate"] {
            if at(&claim, inherited).is_null() {
                set_field(&mut claim, inherited, at(&old, inherited).clone());
            }
        }
        (200, Self::insert(state, &claim, Some(id)))
    }

    fn handle_retrieve_context(state: &State, body: &JsonValue) -> (u16, JsonValue) {
        let tags = strings(at(body, "tags"));
        let mode = at(body, "tagsMatch").as_str().unwrap_or("any");
        let query_words = words(at(body, "query").as_str().unwrap_or(""));
        let relevant = |text: &JsonValue| {
            let have = words(text.as_str().unwrap_or(""));
            query_words.is_empty() || query_words.iter().any(|word| have.contains(word))
        };

        let memories: Vec<JsonValue> = state
            .memories
            .iter()
            .filter(|memory| {
                at(memory, "status").as_str() == Some("active")
                    && tags_match(at(memory, "tags"), &tags, mode)
                    && relevant(at(memory, "content"))
            })
            .map(memory_hit)
            .collect();

        let episodes: Vec<JsonValue> = state
            .episodes
            .iter()
            .filter(|episode| {
                tags_match(at(episode, "tags"), &tags, mode)
                    && relevant(at(episode, "content"))
            })
            .map(episode_hit)
            .collect();

        (
            200,
            json_obj([
                ("query", at(body, "query").clone()),
                ("memories", JsonValue::Array(memories)),
                ("episodes", JsonValue::Array(episodes)),
                ("conflicts", JsonValue::Array(Vec::new())),
            ]),
        )
    }

    fn handle_create_memory(state: &mut State, body: &JsonValue) -> (u16, JsonValue) {
        let keyed = at(body, "key")
            .as_str()
            .and_then(|key| state.memories.iter().find(|memory| is_active_key(memory, key)))
            .cloned();
        match keyed {
            Some(current) if at(&current, "content") == at(body, "content") => {
                let id = at(&current, "id").as_u64().unwrap_or(0);
                let now = jsrt::date::iso_string(state.now);
                let memory = Self::find(state, id).expect("active keyed memory exists");
                set_field(memory, "updatedAt", now.into());
                set_field(memory, "metadata", at(body, "metadata").clone());
                (200, memory.clone())
            }
            Some(current) => {
                let id = at(&current, "id").as_u64().unwrap_or(0);
                Self::supersede(state, id, body)
            }
            None => (200, Self::insert(state, body, None)),
        }
    }

    fn handle_list_memories(state: &State, query: &JsonMap) -> (u16, JsonValue) {
        let tags: Vec<String> = query_str(query, "tags")
            .split(',')
            .filter(|tag| !tag.is_empty())
            .map(String::from)
            .collect();
        let mode_param = query_str(query, "tagsMatch");
        let mode = if mode_param.is_empty() { "any" } else { &mode_param };
        let status = query_str(query, "status");
        let before = query_str(query, "confirmedBefore");

        let mut found: Vec<JsonValue> = state
            .memories
            .iter()
            .filter(|memory| status.is_empty() || at(memory, "status").as_str() == Some(status.as_str()))
            .filter(|memory| tags_match(at(memory, "tags"), &tags, mode))
            .filter(|memory| before.is_empty() || confirmed_key(memory) < before)
            .cloned()
            .collect();
        if query_str(query, "sort") == "confirmed" {
            found.sort_by_key(confirmed_key);
        }
        if let Ok(limit) = query_str(query, "limit").parse::<usize>() {
            found.truncate(limit);
        }
        (200, JsonValue::Array(found))
    }

    fn handle_delete_memory(state: &mut State, id: Option<u64>) -> (u16, JsonValue) {
        let Some(id) = id else {
            return (400, error_json("invalid_input"));
        };
        let mut gone = vec![id];
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            cursor = state
                .memories
                .iter()
                .find(|memory| at(memory, "id").as_u64() == Some(current))
                .and_then(|memory| at(memory, "supersedesId").as_u64());
            gone.extend(cursor);
        }
        let before = state.memories.len();
        state
            .memories
            .retain(|memory| !gone.iter().any(|gone_id| at(memory, "id").as_u64() == Some(*gone_id)));
        (200, json_obj([("deleted", (state.memories.len() < before).into())]))
    }

    fn handle_confirm_memory(state: &mut State, id: Option<u64>, body: &JsonValue) -> (u16, JsonValue) {
        let now = jsrt::date::iso_string(state.now);
        let Some(memory) = id.and_then(|memory_id| Self::find(state, memory_id)) else {
            return (404, error_json("not_found"));
        };
        set_field(memory, "lastConfirmedAt", now.into());
        if let Some(evidence) = Self::evidence(body).as_array().and_then(|items| items.first())
            && let Some(list) = memory.get_mut("evidence").and_then(JsonValue::as_array_mut)
        {
            list.push(evidence.clone());
        }
        (200, memory.clone())
    }

    fn handle_invalidate_memory(state: &mut State, id: Option<u64>, body: &JsonValue) -> (u16, JsonValue) {
        let Some(memory) = id.and_then(|memory_id| Self::find(state, memory_id)) else {
            return (404, error_json("not_found"));
        };
        set_field(memory, "status", "invalidated".into());
        if !at(memory, "metadata").is_object() {
            set_field(memory, "metadata", JsonValue::Object(JsonMap::new()));
        }
        if let Some(metadata) = memory.get_mut("metadata") {
            let reason = json_obj([("reason", at(body, "reason").clone())]);
            set_field(metadata, "invalidation", reason);
        }
        (200, memory.clone())
    }

    fn handle_conflict(state: &mut State, body: &JsonValue) -> (u16, JsonValue) {
        let exists = |id: &JsonValue| state.memories.iter().any(|memory| at(memory, "id") == id);
        if !exists(at(body, "memoryId")) || !exists(at(body, "conflictingId")) {
            return (404, error_json("not_found"));
        }
        state.next_id += 1;
        let conflict = json_obj([
            ("id", state.next_id.into()),
            ("memoryId", at(body, "memoryId").clone()),
            ("conflictingId", at(body, "conflictingId").clone()),
            ("reason", at(body, "reason").clone()),
            ("resolutionStatus", "open".into()),
        ]);
        state.conflicts.push(conflict.clone());
        (200, conflict)
    }

    fn handle_episode(state: &mut State, body: &JsonValue) -> (u16, JsonValue) {
        state.next_id += 1;
        let tags = if at(body, "tags").is_array() {
            at(body, "tags").clone()
        } else {
            JsonValue::Array(Vec::new())
        };
        let episode = json_obj([
            ("id", state.next_id.into()),
            ("session", at(body, "session").clone()),
            ("role", at(body, "role").as_str().unwrap_or("user").into()),
            ("content", at(body, "content").clone()),
            ("source", at(body, "source").clone()),
            ("metadata", at(body, "metadata").clone()),
            ("tags", tags),
            ("createdAt", jsrt::date::iso_string(state.now).into()),
        ]);
        state.episodes.push(episode.clone());
        (
            200,
            json_obj([
                ("episode", episode),
                ("memories", JsonValue::Array(Vec::new())),
            ]),
        )
    }

    fn handle_file_snapshot(state: &mut State, body: &JsonValue) -> (u16, JsonValue) {
        let source = at(body, "source").as_str().unwrap_or("");
        let Some(content) = at(body, "content").as_str().filter(|_| source.starts_with("repo://")) else {
            return (400, error_json("invalid_input"));
        };
        let hash = jsrt::hash::sha256_hex(content.as_bytes());
        if let Some(snapshot) = state.snapshots.iter().find(|entry| {
            let same_source = at(entry, "source").as_str() == Some(source);
            let same_hash = at(entry, "contentHash").as_str() == Some(hash.as_str());
            same_source && same_hash
        }) {
            return (
                200,
                json_obj([
                    ("snapshot", snapshot.clone()),
                    ("episode", JsonValue::Null),
                    ("created", false.into()),
                ]),
            );
        }
        state.next_id += 1;
        let episode = json_obj([
            ("id", state.next_id.into()),
            ("role", "file".into()),
            ("source", source.into()),
            ("content", content.into()),
            ("tags", at(body, "tags").clone()),
            ("createdAt", jsrt::date::iso_string(state.now).into()),
        ]);
        let snapshot = json_obj([
            ("episodeId", state.next_id.into()),
            ("source", source.into()),
            ("contentHash", hash.into()),
        ]);
        state.snapshots.push(snapshot.clone());
        (
            200,
            json_obj([
                ("snapshot", snapshot),
                ("episode", episode),
                ("created", true.into()),
            ]),
        )
    }

    /// One request under `/api`: `(status, body)`.
    pub fn handle(
        &self,
        method: &str,
        path: &str,
        query: &JsonMap,
        body: Option<&JsonValue>,
    ) -> (u16, JsonValue) {
        let mut state = self.lock();
        state.captured.push(Captured {
            method: method.into(),
            path: path.into(),
            query: query.clone(),
            body: body.cloned(),
        });
        let line = format!("{method} {path}");
        if let Some(pos) = state
            .fail_next
            .iter()
            .position(|prefix| line.starts_with(prefix.as_str()))
        {
            state.fail_next.remove(pos);
            return (503, error_json("unavailable"));
        }
        let empty = JsonValue::Object(JsonMap::new());
        let body = body.unwrap_or(&empty);
        let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
        let numeric = |index: usize| {
            segments
                .get(index)
                .and_then(|segment| segment.parse::<u64>().ok())
        };
        match (method, segments.as_slice()) {
            ("GET", ["health"]) => (200, json_obj([("status", "ok".into())])),
            ("POST", ["retrieve-context"]) => Self::handle_retrieve_context(&state, body),
            ("POST", ["semantic-memories"]) => Self::handle_create_memory(&mut state, body),
            ("GET", ["semantic-memories"]) => Self::handle_list_memories(&state, query),
            ("GET", ["semantic-memories", "by-key"]) => {
                let key = query_str(query, "key");
                ok_or_not_found(state.memories.iter().find(|memory| is_active_key(memory, &key)))
            }
            ("GET", ["semantic-memories", _]) => {
                let found = numeric(1).and_then(|id| Self::find(&mut state, id).map(|memory| &*memory));
                ok_or_not_found(found)
            }
            ("DELETE", ["semantic-memories", _]) => Self::handle_delete_memory(&mut state, numeric(1)),
            ("POST", ["semantic-memories", _, "supersede"]) => {
                Self::supersede(&mut state, numeric(1).unwrap_or(0), body)
            }
            ("POST", ["semantic-memories", _, "confirm"]) => {
                Self::handle_confirm_memory(&mut state, numeric(1), body)
            }
            ("POST", ["semantic-memories", _, "invalidate"]) => {
                Self::handle_invalidate_memory(&mut state, numeric(1), body)
            }
            ("POST", ["memory-conflicts"]) => Self::handle_conflict(&mut state, body),
            ("POST", ["episodes"]) => Self::handle_episode(&mut state, body),
            ("POST", ["file-snapshots"]) => Self::handle_file_snapshot(&mut state, body),
            _ => (404, error_json("not_found")),
        }
    }

    fn serve_connection(&self, mut stream: std::net::TcpStream) {
        let Ok(cloned) = stream.try_clone() else { return };
        let mut reader = BufReader::new(cloned);
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let length = read_content_length(&mut reader);
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
        let mut parts = line.split_whitespace();
        let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let (status, answer) = self.dispatch(method, &format!("http://fake{target}"), &body);
        let text = answer.to_string();
        let response = format!(
            "HTTP/1.1 {status} X\r\n\
             content-type: application/json\r\n\
             content-length: {}\r\n\
             connection: close\r\n\r\n{text}",
            text.len()
        );
        let _ = stream.write_all(response.as_bytes());
    }

    /// Serves this fake on a loopback port (one request per connection) until the process ends: its base URL.
    pub fn serve(&self) -> String {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
        let port = listener.local_addr().expect("listener addr").port();
        let fake = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                fake.serve_connection(stream);
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    /// A request URL and body as the fake handles it.
    fn dispatch(&self, method: &str, url: &str, body: &[u8]) -> (u16, JsonValue) {
        let target = url.splitn(4, '/').nth(3).map_or_default(|tail| format!("/{tail}"));
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let path = path.strip_prefix("/api").unwrap_or(path).to_string();
        let query: JsonMap = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (form_decode(key), JsonValue::String(form_decode(value))))
            .collect();
        let body: Option<JsonValue> = (!body.is_empty()).then(|| {
            let text = std::str::from_utf8(body).expect("utf-8 request body");
            ultron_json::parse(text).expect("valid json request body")
        });
        self.handle(method, &path, &query, body.as_ref())
    }
}

impl Transport for FakeMemorantado {
    fn send(
        &self,
        request: HttpRequest,
        _: usize,
        _: std::time::Duration,
        _: &Signal,
    ) -> Result<HttpResponse, TransportError> {
        if self.lock().down {
            return Err(TransportError::Failed);
        }
        let body = request.body.as_deref().unwrap_or(&[]);
        let (status, value) = self.dispatch(&request.method, &request.url, body);
        Ok(HttpResponse {
            status,
            retry_after: None,
            body: if (200..300).contains(&status) {
                value.to_string().into_bytes()
            } else {
                Vec::new()
            },
        })
    }
}
