//! Pure-Rust local `MemoryBackend` backed by `ultron-memory-log` (L0 hot cache, L1 BM25 index, L2 JSONL event log).

use crate::json_ext::JsonExt;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use kernel::Signal;
use kernel_apis::MemoryBackend;
use kernel_apis::memory::{ErrorCode, worker_scope_tags};
use memory_log::{CacheEntry, Event, EventRef, MemoryStore, NewEvent, SearchHit};
use ultron_json::{JsonMap as Map, JsonValue as Value};

const MEMORY_SESSION_ID: &str = "ultron-memory";
const RECALL_LIMIT: usize = 24;
const L0_LIMIT: usize = 12;

fn store_pool() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<MemoryStore>>>> {
    static POOL: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<MemoryStore>>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn shared_store(root: &Path) -> Result<Arc<Mutex<MemoryStore>>, String> {
    let key = root.to_path_buf();
    let mut pool = jsrt::sync::lock(store_pool());
    if let Some(existing) = pool.get(&key) {
        return Ok(existing.clone());
    }
    let store = MemoryStore::open_lazy(&key).map_err(|err| err.to_string())?;
    let handle = Arc::new(Mutex::new(store));
    pool.insert(key, handle.clone());
    Ok(handle)
}

struct TagFilter {
    requested: Vec<String>,
    exact: bool,
    global_tag: Option<String>,
}

impl TagFilter {
    fn from_request(request: &Value) -> Self {
        let requested = string_array(request.get("tags"));
        let exact = request.at("tags_match").as_str() == Some("exact");
        let global_tag = requested.iter().find(|tag| tag.starts_with("ultron:global:")).cloned();
        Self {
            requested,
            exact,
            global_tag,
        }
    }

    /// Returns the tag list to emit if `item_tags` matches this request, or `None` to filter out.
    fn resolve(&self, item_tags: &[String]) -> Option<Vec<String>> {
        if self.requested.is_empty() {
            return Some(item_tags.to_vec());
        }
        if item_tags.is_empty() {
            return self.global_tag.as_ref().map(|tag| vec![tag.clone()]);
        }
        if self.exact {
            return exact_tag_match(item_tags, &self.requested).then(|| self.requested.clone());
        }
        let has_overlap = item_tags.iter().any(|tag| self.requested.contains(tag));
        has_overlap.then(|| item_tags.to_vec())
    }
}

struct ResolvedRecord {
    text: String,
    tags: Value,
    metadata: Value,
}

/// Local `MemoryBackend` using `MemoryStore` (L0 hot cache + lazy L1 BM25 + L2 immutable event log).
pub struct MemoryLogBackend {
    root: PathBuf,
    store: Arc<Mutex<MemoryStore>>,
    filters: Map,
}

impl MemoryLogBackend {
    /// Opens (or reuses the process-shared handle for) a `MemoryStore` at `root`.
    pub fn open(root: impl AsRef<Path>, scope_tags: Map) -> Result<Self, String> {
        let root = root.as_ref().to_path_buf();
        let store = shared_store(&root)?;
        Ok(Self {
            root,
            store,
            filters: scope_tags,
        })
    }

    /// Opens a session-scoped `MemoryLogBackend` with the standard Ultron scope tags.
    pub fn for_session(root: &Path, session_id: &str, cwd: &str, home: &str) -> Result<Self, String> {
        let tags = worker_scope_tags(session_id, cwd, home);
        Self::open(root, tags)
    }

    fn retain_item(&self, store: &mut MemoryStore, item: &Value, now_ms: i64) -> Result<(), String> {
        let content = item.at("content")
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let doc_id = item.at("document_id")
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or("unnamed");
        let update_mode = item.at("update_mode").as_str().unwrap_or("replace");
        let tags = item.get("tags").cloned().unwrap_or_else(|| json!([]));
        let metadata = item.get("metadata").cloned().unwrap_or_else(|| json!({}));

        let mut meta = Map::new();
        meta.insert("source".into(), json!("ultron"));
        meta.insert("document_id".into(), json!(doc_id));
        meta.insert("update_mode".into(), json!(update_mode));
        meta.insert("tags".into(), tags.clone());
        meta.insert("metadata".into(), metadata.clone());

        let (target_session, role, kind) = if update_mode == "append" {
            (sanitize_session_id(doc_id), "episode", "episode")
        } else {
            (MEMORY_SESSION_ID.to_string(), "memory", "fact")
        };

        let stored = store
            .append(
                &target_session,
                NewEvent {
                    ts_ms: now_ms,
                    role: role.to_string(),
                    kind: kind.to_string(),
                    text: content.to_string(),
                    meta,
                },
            )
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;

        if update_mode != "append" {
            let cached = json!({
                "text": content,
                "tags": tags,
                "metadata": metadata,
                "document_id": doc_id,
            });
            store
                .cache_put(
                    doc_id,
                    cached,
                    vec![EventRef::new(&target_session, stored.seq)],
                    now_ms,
                    None,
                )
                .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        }

        Ok(())
    }

    fn default_tags(&self, tags: Value) -> Value {
        if string_array(Some(&tags)).is_empty() {
            self.filters.get("global").cloned().unwrap_or_else(|| json!([]))
        } else {
            tags
        }
    }

    fn document_json(&self, id: &str, text: String, tags: Value, metadata: Value) -> Value {
        json!({
            "id": id,
            "original_text": text,
            "tags": self.default_tags(tags),
            "document_metadata": metadata,
        })
    }
}

impl MemoryBackend for MemoryLogBackend {
    fn namespace(&self) -> String {
        format!("memory-log://{}", self.root.display())
    }

    fn scope_tags(&self) -> Map {
        self.filters.clone()
    }

    fn supports(&self, call: &str) -> bool {
        matches!(call, "recall" | "retain" | "get" | "delete" | "claims" | "reflect")
    }

    fn recall(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let query = request.at("query").as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return Ok(json!({"results": []}));
        }

        let want_world = wants_type(request, "world");
        let want_experience = wants_type(request, "experience");
        let tag_filter = TagFilter::from_request(request);
        let now_ms = current_time_ms();

        let mut store = jsrt::sync::lock(&self.store);
        let mut results = Vec::new();
        let mut seen_keys = HashSet::new();

        if want_world {
            collect_l0_hits(&store, query, now_ms, &tag_filter, &mut seen_keys, &mut results);
        }

        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        store
            .ensure_indexed()
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        collect_l1_hits(
            &store,
            query,
            want_world,
            want_experience,
            &tag_filter,
            &mut seen_keys,
            &mut results,
        );

        Ok(json!({"results": results}))
    }

    fn retain(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let items = request.at("items")
            .as_array()
            .filter(|items| !items.is_empty())
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let now_ms = current_time_ms();
        let mut store = jsrt::sync::lock(&self.store);

        for item in items {
            self.retain_item(&mut store, item, now_ms)?;
        }

        Ok(json!({"success": true, "async": false}))
    }

    fn get(&self, document_id: &str, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let now_ms = current_time_ms();
        let mut store = jsrt::sync::lock(&self.store);
        if let Some(entry) = store
            .cache_get(document_id, now_ms)
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?
        {
            let (text, tags, metadata) = unpack_cache_value(&entry.value);
            return Ok(self.document_json(document_id, text, tags, metadata));
        }
        if store.cache_peek(document_id).is_some() {
            return Err(ErrorCode::UnknownMemory.as_str().to_string());
        }
        if let Some(record) = resolve_l2_event(&store, document_id) {
            return Ok(self.document_json(document_id, record.text, record.tags, record.metadata));
        }
        Err(ErrorCode::UnknownMemory.as_str().to_string())
    }

    fn delete(&self, document_id: &str, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let mut store = jsrt::sync::lock(&self.store);
        let removed = store
            .cache_invalidate_key(document_id)
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;

        if removed {
            let mut meta = Map::new();
            meta.insert("document_id".into(), json!(document_id));
            let _ = store.append(
                MEMORY_SESSION_ID,
                NewEvent {
                    ts_ms: current_time_ms(),
                    role: "system".to_string(),
                    kind: "tombstone".to_string(),
                    text: format!("deleted {document_id}"),
                    meta,
                },
            );
        }

        Ok(json!({
            "success": true,
            "document_id": document_id,
            "memory_units_deleted": usize::from(removed),
        }))
    }

    fn operation(&self, _operation_id: &str, _signal: &Signal) -> Result<Value, String> {
        Err(ErrorCode::UnsupportedApi.as_str().to_string())
    }

    fn unit(&self, unit_id: &str, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let store = jsrt::sync::lock(&self.store);
        if let Some(entry) = store.cache_peek(unit_id) {
            let (text, tags, _) = unpack_cache_value(&entry.value);
            let state = if entry.status.is_active() {
                "active"
            } else {
                "invalidated"
            };
            return Ok(json!({
                "id": unit_id,
                "text": text,
                "tags": self.default_tags(tags),
                "type": "world",
                "document_id": unit_id,
                "state": state,
            }));
        }
        let Some(record) = resolve_l2_event(&store, unit_id) else {
            return Err(ErrorCode::UnknownMemory.as_str().to_string());
        };
        Ok(json!({
            "id": unit_id,
            "text": record.text,
            "tags": self.default_tags(record.tags),
            "type": "world",
            "document_id": unit_id,
            "state": "active",
        }))
    }

    fn reflect(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let query = request.at("query").as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return Ok(json!({"text": ""}));
        }
        let max_tokens = request.at("max_tokens").as_u64().unwrap_or(1024).clamp(64, 4096) as usize;
        let char_budget = max_tokens * 4;
        let tag_filter = TagFilter::from_request(request);
        let now_ms = current_time_ms();

        let mut store = jsrt::sync::lock(&self.store);
        let mut results = Vec::new();
        let mut seen_keys = HashSet::new();
        collect_l0_hits(&store, query, now_ms, &tag_filter, &mut seen_keys, &mut results);
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        store
            .ensure_indexed()
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        collect_l1_hits(&store, query, true, true, &tag_filter, &mut seen_keys, &mut results);
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let entries = hydrate_reflect_entries(&store, results);
        Ok(json!({"text": format_reflect_hits(&entries, char_budget)}))
    }

    fn curate(&self, unit_id: &str, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        if request.at("state").as_str() != Some("invalidated") {
            return Err(ErrorCode::UnsupportedApi.as_str().to_string());
        }
        let now_ms = current_time_ms();
        let reason = request.at("reason").as_str().unwrap_or("invalidated");
        let mut store = jsrt::sync::lock(&self.store);
        let entry = store
            .cache_falsify(unit_id, now_ms)
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?
            .ok_or_else(|| ErrorCode::UnknownMemory.as_str().to_string())?;
        append_tombstone(&mut store, unit_id, reason, now_ms);
        Ok(claim_json(&entry))
    }

    fn mental_model(&self, id: &str, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let key = format!("brief:{id}");
        let store = jsrt::sync::lock(&self.store);
        let Some(entry) = store.cache_peek(&key).filter(|item| item.status.is_active()) else {
            return Ok(Value::Null);
        };
        let (text, _, _) = unpack_cache_value(&entry.value);
        Ok(json!({
            "id": id,
            "content": text,
            "last_refreshed_at": jsrt::date::iso_string(entry.updated_ms),
            "writer": "dreaming",
        }))
    }

    fn create_mental_model(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let id = request.at("id")
            .as_str()
            .filter(|val| !val.is_empty())
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let content = request.at("content").as_str().unwrap_or_default();
        let key = format!("brief:{id}");
        let now_ms = current_time_ms();
        let mut store = jsrt::sync::lock(&self.store);
        store
            .cache_put(
                key,
                json!({"text": content, "tags": [], "metadata": {}}),
                Vec::new(),
                now_ms,
                None,
            )
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        Ok(json!({"id": id, "content": content}))
    }

    fn list(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let wanted_tags = string_array(request.get("tags"));
        let wanted_status = request.at("status").as_str().unwrap_or("active");
        let confirmed_before = request.at("confirmedBefore").as_str().and_then(jsrt::date::parse_date);
        let limit = request.at("limit").as_u64().map_or(200, |val| val as usize);
        let sort_confirmed = request.at("sort").as_str() == Some("confirmed");

        let store = jsrt::sync::lock(&self.store);
        let mut entries: Vec<CacheEntry> = store
            .cache_all()
            .into_iter()
            .filter(|entry| !entry.key.starts_with("brief:"))
            .filter(|entry| matches_claim_status(entry, wanted_status))
            .filter(|entry| matches_exact_or_any_tags(entry, &wanted_tags))
            .filter(|entry| is_confirmed_before(entry, confirmed_before))
            .collect();

        if sort_confirmed {
            entries.sort_by_key(|entry| entry.last_confirmed_ms.unwrap_or(entry.updated_ms));
        } else {
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.updated_ms));
        }
        entries.truncate(limit);

        let claims: Vec<Value> = entries.iter().map(claim_json).collect();
        Ok(json!({"claims": claims}))
    }

    fn confirm(&self, id: &str, _request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let mut store = jsrt::sync::lock(&self.store);
        let entry = store
            .cache_confirm(id, current_time_ms())
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?
            .ok_or_else(|| ErrorCode::UnknownMemory.as_str().to_string())?;
        Ok(claim_json(&entry))
    }

    fn supersede(&self, id: &str, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let text = request.at("text")
            .as_str()
            .map(str::trim)
            .filter(|val| !val.is_empty())
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;

        let now_ms = current_time_ms();
        let mut store = jsrt::sync::lock(&self.store);
        let prev = store
            .cache_peek(id)
            .ok_or_else(|| ErrorCode::UnknownMemory.as_str().to_string())?;

        let (_, prev_tags, prev_meta) = unpack_cache_value(&prev.value);
        let metadata = request
            .get("metadata")
            .filter(|val| val.is_object())
            .cloned()
            .unwrap_or(prev_meta);

        let mut meta = Map::new();
        meta.insert("source".into(), json!("ultron"));
        meta.insert("document_id".into(), json!(id));
        meta.insert("tags".into(), prev_tags.clone());
        meta.insert("metadata".into(), metadata.clone());
        let stored = store
            .append(
                MEMORY_SESSION_ID,
                NewEvent {
                    ts_ms: now_ms,
                    role: "memory".to_string(),
                    kind: "supersede".to_string(),
                    text: text.to_string(),
                    meta,
                },
            )
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;

        let value = json!({"text": text, "tags": prev_tags, "metadata": metadata, "document_id": id});
        let entry = store
            .cache_supersede(
                id,
                id,
                value,
                vec![EventRef::new(MEMORY_SESSION_ID, stored.seq)],
                now_ms,
            )
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        Ok(claim_json(&entry))
    }

    fn conflict(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }
        let left = request.at("id")
            .as_str()
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let right = request.at("conflictingId")
            .as_str()
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let mut store = jsrt::sync::lock(&self.store);
        let marked = store
            .cache_mark_conflict(left, right, current_time_ms())
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        if !marked {
            return Err(ErrorCode::UnknownMemory.as_str().to_string());
        }
        Ok(json!({"id": left, "conflictingId": right, "status": "contested"}))
    }
}

fn collect_l0_hits(
    store: &MemoryStore,
    query: &str,
    now_ms: i64,
    tag_filter: &TagFilter,
    seen_keys: &mut HashSet<String>,
    results: &mut Vec<Value>,
) {
    let hot = store.hot_cache(now_ms, 2000);
    for (score, entry) in score_hot_cache(&hot, query, L0_LIMIT * 4) {
        let (text, raw_tags, metadata) = unpack_cache_value(&entry.value);
        let item_tags = string_array(Some(&raw_tags));
        let Some(emit_tags) = tag_filter.resolve(&item_tags) else {
            continue;
        };
        if !seen_keys.insert(entry.key.clone()) {
            continue;
        }
        results.push(json!({
            "id": entry.key,
            "document_id": entry.key,
            "text": text,
            "type": "world",
            "score": score,
            "tags": emit_tags,
            "metadata": metadata,
        }));
        if results.len() >= L0_LIMIT {
            break;
        }
    }
}

fn collect_l1_hits(
    store: &MemoryStore,
    query: &str,
    want_world: bool,
    want_experience: bool,
    tag_filter: &TagFilter,
    seen_keys: &mut HashSet<String>,
    results: &mut Vec<Value>,
) {
    for hit in store.sessions_search(query, None, RECALL_LIMIT * 2) {
        if results.len() >= RECALL_LIMIT {
            break;
        }
        let is_memory = hit.role == "memory" || hit.session_id.starts_with("memorantado-");
        if (is_memory && !want_world) || (!is_memory && !want_experience) {
            continue;
        }
        let event = store
            .sessions_read(&hit.session_id, hit.seq, hit.seq)
            .ok()
            .and_then(|mut list| list.pop());
        let Some(value) = hydrate_l1_hit(&hit, event.as_ref(), is_memory, tag_filter, seen_keys) else {
            continue;
        };
        results.push(value);
    }
}

fn hydrate_l1_hit(
    hit: &SearchHit,
    event: Option<&Event>,
    is_memory: bool,
    tag_filter: &TagFilter,
    seen_keys: &mut HashSet<String>,
) -> Option<Value> {
    let doc_id = event.and_then(|ev| ev.meta.get("document_id")).and_then(Value::as_str);
    let dedup_key = doc_id.map_or_else(|| format!("{}:{}", hit.session_id, hit.seq), str::to_string);
    if seen_keys.contains(&dedup_key) {
        return None;
    }

    let raw_tags = event.and_then(|ev| ev.meta.get("tags"));
    let item_tags = string_array(raw_tags);
    let emit_tags = tag_filter.resolve(&item_tags)?;
    seen_keys.insert(dedup_key.clone());

    let metadata = event
        .and_then(|ev| ev.meta.get("metadata"))
        .filter(|val| val.is_object())
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "session_id": hit.session_id,
                "seq": hit.seq,
                "role": hit.role,
                "kind": hit.kind,
            })
        });
    let kind = if is_memory { "world" } else { "experience" };

    Some(json!({
        "id": dedup_key,
        "document_id": doc_id.unwrap_or(&hit.session_id),
        "text": hit.snippet,
        "type": kind,
        "score": hit.score,
        "tags": emit_tags,
        "metadata": metadata,
    }))
}

fn wants_type(request: &Value, kind: &str) -> bool {
    request.at("types")
        .as_array()
        .is_none_or(|types| types.iter().any(|item| item.as_str() == Some(kind)))
}

fn string_array(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn exact_tag_match(left: &[String], right: &[String]) -> bool {
    left.len() == right.len() && left.iter().all(|tag| right.contains(tag))
}

fn score_hot_cache(entries: &[CacheEntry], query: &str, limit: usize) -> Vec<(f64, CacheEntry)> {
    let terms: Vec<String> = query
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|tok| tok.len() >= 2)
        .map(str::to_lowercase)
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let mut scored = Vec::new();
    for entry in entries {
        let (text, _, _) = unpack_cache_value(&entry.value);
        let haystack = format!("{} {}", entry.key.to_lowercase(), text.to_lowercase());
        let matched = terms.iter().filter(|term| haystack.contains(term.as_str())).count();
        if matched == 0 {
            continue;
        }
        let score = matched as f64 / terms.len() as f64;
        scored.push((score, entry.clone()));
    }

    scored.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| right.1.access_count.cmp(&left.1.access_count))
    });
    scored.truncate(limit);
    scored
}

fn unpack_cache_value(value: &Value) -> (String, Value, Value) {
    if let Some(text) = value.as_str() {
        return (text.to_string(), json!([]), json!({}));
    }
    let text = value.at("text").as_str().unwrap_or_default().to_string();
    let tags = value.get("tags").cloned().unwrap_or_else(|| json!([]));
    let metadata = value.get("metadata").cloned().unwrap_or_else(|| json!({}));
    (text, tags, metadata)
}

fn sanitize_session_id(raw: &str) -> String {
    let clean: String = raw
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "ultron-episode".to_string()
    } else {
        format!("ultron-ep-{clean}")
    }
}

fn append_tombstone(store: &mut MemoryStore, doc_id: &str, reason: &str, now_ms: i64) {
    let mut meta = Map::new();
    meta.insert("document_id".into(), json!(doc_id));
    meta.insert("reason".into(), json!(reason));
    let _ = store.append(
        MEMORY_SESSION_ID,
        NewEvent {
            ts_ms: now_ms,
            role: "system".to_string(),
            kind: "tombstone".to_string(),
            text: format!("invalidated {doc_id}: {reason}"),
            meta,
        },
    );
}

fn matches_claim_status(entry: &CacheEntry, wanted: &str) -> bool {
    match wanted {
        "active" => entry.status.is_active(),
        "invalidated" | "falsified" => entry.status == memory_log::BeliefStatus::Falsified,
        "superseded" => entry.status == memory_log::BeliefStatus::Superseded,
        "all" => true,
        other => entry.status.as_str() == other,
    }
}

fn matches_exact_or_any_tags(entry: &CacheEntry, wanted_tags: &[String]) -> bool {
    if wanted_tags.is_empty() {
        return true;
    }
    let (_, raw_tags, _) = unpack_cache_value(&entry.value);
    let item_tags = string_array(Some(&raw_tags));
    exact_tag_match(&item_tags, wanted_tags)
}

fn is_confirmed_before(entry: &CacheEntry, cutoff: Option<i64>) -> bool {
    let confirmed_at = entry.last_confirmed_ms.unwrap_or(entry.updated_ms);
    cutoff.is_none_or(|limit| confirmed_at < limit)
}

fn claim_json(entry: &CacheEntry) -> Value {
    let (text, tags, metadata) = unpack_cache_value(&entry.value);
    let kind = metadata.at("ultron_type").as_str().unwrap_or("fact");
    let status = match entry.status {
        memory_log::BeliefStatus::Falsified => "invalidated",
        memory_log::BeliefStatus::Superseded => "superseded",
        _ => "active",
    };
    let updated_iso = jsrt::date::iso_string(entry.updated_ms);
    let confirmed_iso = jsrt::date::iso_string(entry.last_confirmed_ms.unwrap_or(entry.updated_ms));
    json!({
        "id": entry.key,
        "key": entry.key,
        "kind": kind,
        "text": text,
        "tags": tags,
        "metadata": metadata,
        "status": status,
        "beliefStatus": entry.status.as_str(),
        "lastConfirmedAt": confirmed_iso,
        "createdAt": updated_iso,
    })
}

fn resolve_l2_event(store: &MemoryStore, id: &str) -> Option<ResolvedRecord> {
    let (session_id, seq_str) = id.rsplit_once(':')?;
    if session_id.is_empty() {
        return None;
    }
    let seq: u64 = seq_str.parse().ok()?;
    let event = store.sessions_read(session_id, seq, seq).ok()?.pop()?;
    if event.kind == "tombstone" {
        return None;
    }
    if session_id == MEMORY_SESSION_ID
        && let Some(doc_id) = event.meta.get("document_id").and_then(Value::as_str)
        && !store.cache_peek(doc_id).is_some_and(|entry| entry.status.is_active())
    {
        return None;
    }
    let tags = event.meta.get("tags").cloned().unwrap_or_else(|| json!([]));
    let metadata = event
        .meta
        .get("metadata")
        .filter(|val| val.is_object())
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "session_id": session_id,
                "seq": seq,
                "role": event.role,
                "kind": event.kind,
            })
        });
    Some(ResolvedRecord {
        text: event.text,
        tags,
        metadata,
    })
}

fn resolve_hit_full_text(store: &MemoryStore, hit: &Value) -> Option<String> {
    let id = hit.at("id").as_str()?;
    if let Some(entry) = store.cache_peek(id) {
        if !entry.status.is_active() {
            return None;
        }
        return Some(unpack_cache_value(&entry.value).0);
    }
    if let Some(record) = resolve_l2_event(store, id) {
        return Some(record.text);
    }
    hit.at("text").as_str().map(str::to_string)
}

fn hydrate_reflect_entries(store: &MemoryStore, mut results: Vec<Value>) -> Vec<(String, String)> {
    results.sort_by(|left, right| {
        let lscore = left.at("score").as_f64().unwrap_or(0.0);
        let rscore = right.at("score").as_f64().unwrap_or(0.0);
        rscore.total_cmp(&lscore)
    });
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for hit in results {
        let Some(id) = hit.at("id").as_str() else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let Some(text) = resolve_hit_full_text(store, &hit) else {
            continue;
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            entries.push((id.to_string(), trimmed.to_string()));
        }
    }
    entries
}

fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn append_reflect_block(out: &mut String, id: &str, body: &str, max_bytes: usize) -> bool {
    let block = format!("[{id}] {body}");
    let sep = if out.is_empty() { "" } else { "\n\n" };
    let Some(avail) = max_bytes.checked_sub(out.len() + sep.len()).filter(|&n| n > 0) else {
        return false;
    };
    let slice = truncate_utf8(&block, avail);
    if slice.is_empty() {
        return false;
    }
    out.push_str(sep);
    out.push_str(slice);
    slice.len() == block.len()
}

fn format_reflect_hits(entries: &[(String, String)], max_bytes: usize) -> String {
    let mut out = String::new();
    for (id, body) in entries {
        if !append_reflect_block(&mut out, id, body, max_bytes) {
            break;
        }
    }
    if out.is_empty() {
        "No matching memories found.".to_string()
    } else {
        out
    }
}

fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| i64::try_from(dur.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
mod tests {
    use super::*;
    use kernel::store::MemoryDocumentStore;
    use kernel_apis::{MemoryService, worker_gate};
    use crate::test_tmp::tempdir;

    fn recall_exact(backend: &MemoryLogBackend, query: &str, tag: &str, signal: &Signal) -> Vec<Value> {
        let req = json!({
            "query": query,
            "types": ["world"],
            "tags": [tag],
            "tags_match": "exact",
        });
        let out = backend.recall(&req, signal).unwrap();
        out.at("results").as_array().cloned().unwrap_or_default()
    }

    fn prepare_one(service: &MemoryService, query: &str, task: &str, scope: &str, signal: &Signal) -> String {
        let mut req = Map::new();
        req.insert("query".into(), json!(query));
        req.insert("taskId".into(), json!(task));
        req.insert("scope".into(), json!(scope));
        let out = service.prepare(&req, signal).unwrap();
        let hits = out.at("results").as_array().unwrap();
        assert_eq!(hits.len(), 1);
        hits[0].at("text").as_str().unwrap().to_string()
    }

    #[test]
    fn retain_recall_get_delete() {
        let dir = tempdir().unwrap();
        let backend = MemoryLogBackend::for_session(dir.path(), "s1", "/proj", "/home").unwrap();
        let signal = Signal::new();

        let item = json!({
            "document_id": "doc-1",
            "content": "The deploy server runs in Lisbon timezone Europe/Lisbon",
            "tags": ["ultron:project:abc"],
            "metadata": {"ultron_type": "fact"},
            "update_mode": "replace"
        });
        let retained = backend.retain(&json!({"items": [item]}), &signal).unwrap();
        assert_eq!(retained.at("success").as_bool(), Some(true));
        assert_eq!(retained.at("async").as_bool(), Some(false));

        let got = backend.get("doc-1", &signal).unwrap();
        assert_eq!(
            got.at("original_text").as_str(),
            Some("The deploy server runs in Lisbon timezone Europe/Lisbon")
        );

        let results = recall_exact(&backend, "Lisbon timezone", "ultron:project:abc", &signal);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].at("document_id").as_str(), Some("doc-1"));

        let deleted = backend.delete("doc-1", &signal).unwrap();
        assert_eq!(deleted.at("memory_units_deleted").as_u64(), Some(1));
        assert!(backend.get("doc-1", &signal).is_err());

        let after_delete = recall_exact(&backend, "Lisbon timezone", "ultron:project:abc", &signal);
        assert!(after_delete.is_empty());
    }

    #[test]
    fn service_prepare_and_turn_recall() {
        let dir = tempdir().unwrap();
        {
            let mut seed = MemoryStore::open(dir.path()).unwrap();
            seed.append(
                "agy-imported",
                NewEvent {
                    ts_ms: 1000,
                    role: "user".to_string(),
                    kind: "user_input".to_string(),
                    text: "Remember our Alfama espresso spot in Lisbon".to_string(),
                    meta: Map::new(),
                },
            )
            .unwrap();
        }

        let raw = MemoryLogBackend::for_session(dir.path(), "s1", "/proj", "/home").unwrap();
        let docs = Arc::new(MemoryDocumentStore::default());
        let service = MemoryService::new(docs, Arc::new(raw), worker_gate()).unwrap();
        let signal = Signal::new();

        let mut prop = Map::new();
        prop.insert("text".into(), json!("Project builds with cargo workspace"));
        prop.insert("scope".into(), json!("project"));
        prop.insert("evidence".into(), json!([{"ref": "Cargo.toml"}]));
        let proposed = service.propose(&prop, &signal).unwrap();
        assert_eq!(proposed.at("state").as_str(), Some("stored"));

        let proj_text = prepare_one(&service, "cargo workspace", "t1", "project", &signal);
        assert!(proj_text.contains("cargo workspace"));

        let glob_text = prepare_one(&service, "Alfama espresso", "t2", "global", &signal);
        assert!(glob_text.contains("Alfama"));

        let turn_hits = service.recall_for_turn("Alfama cargo workspace", 10, &signal).unwrap();
        assert!(turn_hits.iter().any(|hit| hit.at("scope").as_str() == Some("project")));
        assert!(turn_hits.iter().any(|hit| hit.at("scope").as_str() == Some("global")));
    }

    #[test]
    fn default_backend_selection() {
        let dir = tempdir().unwrap();
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap();
        let settings = config::settings::SettingsManager::create(dir.path(), &agent, false);

        let empty_env = |_: &str| None;
        let default_choice = crate::compose::memory_backend(&empty_env, &settings, &agent);
        assert_eq!(default_choice.memory_log, Some(agent.join("memory-log")));

        let isolated_env = |key: &str| {
            let off_key = key == "ULTRON_HINDSIGHT_URL" || key == "ULTRON_MEMORANTADO_URL";
            off_key.then(|| "off".to_string())
        };
        let off_choice = crate::compose::memory_backend(&isolated_env, &settings, &agent);
        assert!(off_choice.memory_log.is_none());
    }

    #[test]
    fn memory_log_chosen_but_turned_off_is_no_memory_and_never_probes_memorantado() {
        let dir = tempdir().unwrap();
        let agent = dir.path().join("agent");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::write(agent.join("settings.json"), r#"{"memory": {"backend": "memory-log"}}"#).unwrap();
        let settings = config::settings::SettingsManager::create(dir.path(), &agent, false);
        let memorantado = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        memorantado.set_nonblocking(true).unwrap();
        let url = format!("http://{}", memorantado.local_addr().unwrap());
        let env = |key: &str| match key {
            config::paths::ENV_MEMORY_LOG_DIR => Some("off".to_string()),
            memorantado::resolve::MEMORANTADO_URL_ENV => Some(url.clone()),
            _ => None,
        };
        let choice = crate::compose::memory_backend(&env, &settings, &agent);
        assert_eq!(
            memorantado.accept().map(|_| ()).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "memorantado was contacted"
        );
        assert_eq!(
            (choice.backend, choice.hindsight.is_none(), choice.memory_log),
            (memorantado::Backend::Off, true, None)
        );
    }

    #[test]
    fn belief_claims_lifecycle() {
        let dir = tempdir().unwrap();
        let backend = MemoryLogBackend::for_session(dir.path(), "s1", "/proj", "/home").unwrap();
        let signal = Signal::new();

        let first = json!({
            "document_id": "b1",
            "content": "Build uses cargo",
            "tags": ["ultron:project:p1"],
            "update_mode": "replace"
        });
        let second = json!({
            "document_id": "b2",
            "content": "Build uses make",
            "tags": ["ultron:project:p1"],
            "update_mode": "replace"
        });
        backend.retain(&json!({"items": [first, second]}), &signal).unwrap();

        let listed = backend
            .list(&json!({"tags": ["ultron:project:p1"], "sort": "confirmed"}), &signal)
            .unwrap();
        assert_eq!(listed.at("claims").as_array().unwrap().len(), 2);

        let confirmed = backend.confirm("b1", &json!({}), &signal).unwrap();
        assert_eq!(confirmed.at("beliefStatus").as_str(), Some("confirmed"));

        let contested = backend
            .conflict(
                &json!({"id": "b1", "conflictingId": "b2", "reason": "build tool differs"}),
                &signal,
            )
            .unwrap();
        assert_eq!(contested.at("status").as_str(), Some("contested"));

        let superseded = backend
            .supersede("b1", &json!({"text": "Build uses cargo workspace"}), &signal)
            .unwrap();
        assert_eq!(superseded.at("text").as_str(), Some("Build uses cargo workspace"));

        let falsified = backend
            .curate(
                "b2",
                &json!({"state": "invalidated", "reason": "make removed"}),
                &signal,
            )
            .unwrap();
        assert_eq!(falsified.at("status").as_str(), Some("invalidated"));

        let active = backend
            .list(&json!({"tags": ["ultron:project:p1"], "status": "active"}), &signal)
            .unwrap();
        assert_eq!(active.at("claims").as_array().unwrap().len(), 1);
    }

    #[test]
    fn memory_get_reads_imported_bare_string_l0_and_l2_events_and_rejects_misses() {
        let dir = tempdir().unwrap();
        let imported_key = "ultron:claude-code:session:0137758a-3735-412b-90c7-b0b7fb356fad:part:17";
        let imported_text = "EOD - dayshift - 2026-09-30
Status: On track
Progress:
• Shipped feature";
        let l2_text = "Detailed checklist for quarterly release rollback verification steps.";
        let l2_id;
        {
            let mut seed = MemoryStore::open(dir.path()).unwrap();
            seed.cache_put(imported_key, json!(imported_text), Vec::new(), 1_000, None)
                .unwrap();
            let ev = seed
                .append(
                    "claude-imported",
                    NewEvent {
                        ts_ms: 2_000,
                        role: "user".to_string(),
                        kind: "user_input".to_string(),
                        text: l2_text.to_string(),
                        meta: Map::new(),
                    },
                )
                .unwrap();
            l2_id = format!("claude-imported:{}", ev.seq);
        }

        let backend = MemoryLogBackend::for_session(dir.path(), "s1", "/proj-a", "/home/u").unwrap();
        let signal = Signal::new();

        let raw_l0 = backend.get(imported_key, &signal).unwrap();
        assert_eq!(raw_l0.at("original_text").as_str(), Some(imported_text));
        assert_eq!(raw_l0.at("tags"), backend.scope_tags().at("global"));

        let raw_l2 = backend.get(&l2_id, &signal).unwrap();
        assert_eq!(raw_l2.at("original_text").as_str(), Some(l2_text));
        assert_eq!(raw_l2.at("tags"), backend.scope_tags().at("global"));

        let raw_l2_unit = backend.unit(&l2_id, &signal).unwrap();
        assert_eq!(raw_l2_unit.at("text").as_str(), Some(l2_text));
        assert_eq!(raw_l2_unit.at("state").as_str(), Some("active"));
        assert_eq!(raw_l2_unit.at("tags"), backend.scope_tags().at("global"));

        assert_eq!(backend.get("no-such-id", &signal), Err("UNKNOWN_MEMORY".into()));
        assert_eq!(backend.unit("no-such-id", &signal), Err("UNKNOWN_MEMORY".into()));

        let docs = Arc::new(MemoryDocumentStore::default());
        let service = MemoryService::new(docs, Arc::new(backend), worker_gate()).unwrap();

        let got_l0 = service
            .get(&json!({"id": imported_key}).as_object().unwrap().clone(), &signal)
            .unwrap();
        assert_eq!(got_l0.at("scope").as_str(), Some("global"));
        assert_eq!(got_l0.at("state").as_str(), Some("stored"));
        assert_eq!(got_l0.at("content").as_str(), Some(imported_text));
        assert!(got_l0.at("operation").is_null());

        let got_l2 = service
            .get(&json!({"id": l2_id}).as_object().unwrap().clone(), &signal)
            .unwrap();
        assert_eq!(got_l2.at("scope").as_str(), Some("global"));
        assert_eq!(got_l2.at("state").as_str(), Some("stored"));
        assert_eq!(got_l2.at("content").as_str(), Some(l2_text));

        let backend_b = MemoryLogBackend::for_session(dir.path(), "s2", "/proj-b", "/home/u").unwrap();
        let proj_b_tags = backend_b.scope_tags().at("project").clone();
        backend_b
            .retain(
                &json!({"items": [{
                    "document_id": "proj-b-secret",
                    "content": "Project B private key policy",
                    "tags": proj_b_tags,
                    "update_mode": "replace"
                }]}),
                &signal,
            )
            .unwrap();
        let err = service
            .get(&json!({"id": "proj-b-secret"}).as_object().unwrap().clone(), &signal)
            .unwrap_err();
        assert_eq!(err.code, "UNKNOWN_MEMORY");

        backend_b
            .curate(
                "proj-b-secret",
                &json!({"state": "invalidated", "reason": "stale"}),
                &signal,
            )
            .unwrap();
        assert_eq!(
            backend_b.get("proj-b-secret", &signal),
            Err("UNKNOWN_MEMORY".into()),
            "falsified L0 entry must return UNKNOWN_MEMORY"
        );
    }

    fn reflect_text(service: &MemoryService, query: &str, scope: Option<&str>, signal: &Signal) -> String {
        let mut req = Map::new();
        req.insert("query".into(), json!(query));
        if let Some(scope) = scope {
            req.insert("scope".into(), json!(scope));
        }
        service.reflect(&req, signal).unwrap().at("text")
            .as_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn memory_reflect_returns_full_text_respects_scope_budget_and_abort() {
        let dir = tempdir().unwrap();
        let long_template = format!(
            "EOD - dayshift - YYYY-MM-DD
Status: On track
Progress:
• {}
Blockers:
• None
Next:
• {}",
            "Detailed bullet alpha ".repeat(12).trim_end(),
            "Follow-up verification step ".repeat(10).trim_end(),
        );
        assert!(
            long_template.len() > 300,
            "test fixture must exceed 100-char L1 snippet"
        );
        let l2_long = format!(
            "Global architecture guide with unicode café — {}",
            "extended detail section ".repeat(12).trim_end()
        );
        {
            let mut seed = MemoryStore::open(dir.path()).unwrap();
            seed.cache_put("imported-eod", json!(long_template), Vec::new(), 1_000, None)
                .unwrap();
            seed.append(
                "imported-l2",
                NewEvent {
                    ts_ms: 2_000,
                    role: "user".to_string(),
                    kind: "user_input".to_string(),
                    text: l2_long.clone(),
                    meta: Map::new(),
                },
            )
            .unwrap();
        }

        let backend_a = MemoryLogBackend::for_session(dir.path(), "s1", "/proj-a", "/home/u").unwrap();
        let backend_b = MemoryLogBackend::for_session(dir.path(), "s2", "/proj-b", "/home/u").unwrap();
        let signal = Signal::new();

        assert!(backend_a.supports("reflect"));
        backend_a
            .retain(
                &json!({"items": [{
                    "document_id": "proj-a-note",
                    "content": "Project A deploys via cargo xtask release",
                    "tags": backend_a.scope_tags().at("project"),
                    "update_mode": "replace"
                }, {
                    "document_id": "sess-a-note",
                    "content": "Session s1 working note on cargo xtask",
                    "tags": backend_a.scope_tags().at("session"),
                    "update_mode": "replace"
                }]}),
                &signal,
            )
            .unwrap();
        backend_b
            .retain(
                &json!({"items": [{
                    "document_id": "proj-b-note",
                    "content": "Project B secret cargo xtask credentials",
                    "tags": backend_b.scope_tags().at("project"),
                    "update_mode": "replace"
                }]}),
                &signal,
            )
            .unwrap();

        let docs = Arc::new(MemoryDocumentStore::default());
        let service = MemoryService::new(docs, Arc::new(backend_a), worker_gate()).unwrap();

        let text = reflect_text(&service, "EOD dayshift Progress Blockers", None, &signal);
        assert!(text.contains("[imported-eod]"), "missing id header: {text}");
        assert!(
            text.contains(&long_template),
            "reflect must return full text rather than truncated snippet: {text}"
        );

        let l2_body = reflect_text(&service, "Global architecture guide unicode", Some("global"), &signal);
        assert!(
            l2_body.contains(&l2_long),
            "reflect must hydrate full L2 event text: {l2_body}"
        );

        let proj_text = reflect_text(&service, "cargo xtask", Some("project"), &signal);
        assert!(proj_text.contains("Project A deploys via cargo xtask release"));
        assert!(!proj_text.contains("Project B secret"));
        assert!(!proj_text.contains("Session s1 working note"));

        let sess_text = reflect_text(&service, "cargo xtask", Some("session"), &signal);
        assert!(sess_text.contains("Session s1 working note"));
        assert!(!sess_text.contains("Project A deploys"));

        let no_match = reflect_text(&service, "zzzznonexistenttoken9999", None, &signal);
        assert_eq!(no_match, "No matching memories found.");

        let backend_budget = MemoryLogBackend::for_session(dir.path(), "s1", "/proj-a", "/home/u").unwrap();
        let budgeted = backend_budget
            .reflect(
                &json!({
                    "query": "Global architecture guide unicode EOD dayshift",
                    "tags": [backend_budget.scope_tags().at("global").idx(0)],
                    "tags_match": "any_strict",
                    "max_tokens": 64
                }),
                &signal,
            )
            .unwrap();
        let budgeted_text = budgeted.at("text").as_str().unwrap();
        assert!(
            budgeted_text.len() <= 64 * 4,
            "must respect max_tokens * 4 byte/char cap"
        );

        let aborted = Signal::new();
        aborted.abort("cancelled");
        let abort_err = backend_budget
            .reflect(&json!({"query": "EOD", "tags": []}), &aborted)
            .unwrap_err();
        assert_eq!(abort_err, "ABORTED");
    }

    struct Lcg(u64);

    impl Lcg {
        fn next_u64(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0
        }

        fn below(&mut self, upper: usize) -> usize {
            (self.next_u64() as usize) % upper
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum DocStatus {
        Alive,
        Deleted,
        Falsified,
    }

    #[derive(Clone)]
    struct FuzzDoc {
        id: String,
        owner_proj: Option<usize>,
        text: String,
        token: String,
        status: DocStatus,
        l2_only: bool,
    }

    struct FuzzWorld {
        seed: u64,
        rng: Lcg,
        signal: Signal,
        backends: [MemoryLogBackend; 2],
        services: [MemoryService; 2],
        docs: Vec<FuzzDoc>,
        next_doc: usize,
    }

    impl FuzzWorld {
        fn new(dir: &Path, seed: u64) -> Self {
            let ba = MemoryLogBackend::for_session(dir, "sa", "/fuzz/proj-a", "/fuzz/home").unwrap();
            let bb = MemoryLogBackend::for_session(dir, "sb", "/fuzz/proj-b", "/fuzz/home").unwrap();
            let sa = MemoryService::new(
                Arc::new(MemoryDocumentStore::default()),
                Arc::new(MemoryLogBackend::for_session(dir, "sa", "/fuzz/proj-a", "/fuzz/home").unwrap()),
                worker_gate(),
            )
            .unwrap();
            let sb = MemoryService::new(
                Arc::new(MemoryDocumentStore::default()),
                Arc::new(MemoryLogBackend::for_session(dir, "sb", "/fuzz/proj-b", "/fuzz/home").unwrap()),
                worker_gate(),
            )
            .unwrap();
            Self {
                seed,
                rng: Lcg(seed.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15)),
                signal: Signal::new(),
                backends: [ba, bb],
                services: [sa, sb],
                docs: Vec::new(),
                next_doc: 0,
            }
        }

        fn assert_no_leaks(&self, actor: usize, text: &str, ctx: &str) {
            let other = 1 - actor;
            for doc in &self.docs {
                assert!(
                    doc.owner_proj != Some(other) || !text.contains(&doc.token),
                    "{ctx}: leaked other project doc {}",
                    doc.token
                );
                assert!(
                    doc.status == DocStatus::Alive || !text.contains(&doc.token),
                    "{ctx}: resurrected dead doc {}",
                    doc.token
                );
            }
        }

        fn op_retain(&mut self, actor: usize, ctx: &str) {
            let tok = format!("fz{}k{}x", self.seed, self.next_doc);
            let doc_id = format!("ret-{}-{}", self.seed, self.next_doc);
            self.next_doc += 1;
            let is_global = self.rng.below(3) == 0;
            let tags = self.backends[actor].scope_tags().at(if is_global { "global" } else { "project" }).clone();
            let text = format!("Retained café — {tok} payload {}", "detail ".repeat(4))
                .trim_end()
                .to_string();
            self.backends[actor]
                .retain(
                    &json!({"items": [{
                        "document_id": doc_id,
                        "content": text,
                        "tags": tags,
                        "update_mode": "replace"
                    }]}),
                    &self.signal,
                )
                .unwrap_or_else(|e| panic!("{ctx}: retain failed: {e}"));
            self.docs.push(FuzzDoc {
                id: doc_id,
                owner_proj: (!is_global).then_some(actor),
                text,
                token: tok,
                status: DocStatus::Alive,
                l2_only: false,
            });
        }

        fn op_propose(&mut self, actor: usize, ctx: &str) {
            let tok = format!("fz{}p{}x", self.seed, self.next_doc);
            self.next_doc += 1;
            let is_global = self.rng.below(3) == 0;
            let scope = if is_global { "global" } else { "project" };
            let text = format!("Proposed note • {tok} body");
            let prop = self.services[actor]
                .propose(
                    json!({"text": text, "scope": scope, "evidence": [{"ref": "fuzz.rs"}]})
                        .as_object()
                        .unwrap(),
                    &self.signal,
                )
                .unwrap_or_else(|e| panic!("{ctx}: propose failed: {e}"));
            self.docs.push(FuzzDoc {
                id: prop.at("memoryId").as_str().unwrap().to_string(),
                owner_proj: (!is_global).then_some(actor),
                text,
                token: tok,
                status: DocStatus::Alive,
                l2_only: false,
            });
        }

        fn op_import(&mut self, step: usize) {
            let tok = format!("fz{}i{}x", self.seed, self.next_doc);
            self.next_doc += 1;
            let make_l2 = self.rng.below(2) == 0;
            let text = format!("Imported template — {tok} {}", "section ".repeat(6))
                .trim_end()
                .to_string();
            let mut store = jsrt::sync::lock(&self.backends[0].store);
            let id = if make_l2 {
                let ev = store
                    .append(
                        "fuzz-import",
                        NewEvent {
                            ts_ms: 1_000 + step as i64,
                            role: "user".to_string(),
                            kind: "user_input".to_string(),
                            text: text.clone(),
                            meta: Map::new(),
                        },
                    )
                    .unwrap();
                format!("fuzz-import:{}", ev.seq)
            } else {
                let key = format!("ultron:import:s{}:part:{}", self.seed, self.next_doc);
                store
                    .cache_put(&key, json!(text), Vec::new(), 1_000 + step as i64, None)
                    .unwrap();
                key
            };
            self.docs.push(FuzzDoc {
                id,
                owner_proj: None,
                text,
                token: tok,
                status: DocStatus::Alive,
                l2_only: make_l2,
            });
        }

        fn op_get(&mut self, actor: usize, ctx: &str) {
            if self.docs.is_empty() {
                return;
            }
            let doc = &self.docs[self.rng.below(self.docs.len())];
            let visible = doc.status == DocStatus::Alive && (doc.owner_proj.is_none() || doc.owner_proj == Some(actor));
            let res = self.services[actor].get(json!({"id": doc.id}).as_object().unwrap(), &self.signal);
            if visible {
                let val = res.unwrap_or_else(|e| panic!("{ctx}: visible get failed for {}: {e}", doc.id));
                assert_eq!(val.at("content").as_str(), Some(doc.text.as_str()), "{ctx}: content mismatch");
                let expected_scope = if doc.owner_proj.is_none() { "global" } else { "project" };
                assert_eq!(val.at("scope").as_str(), Some(expected_scope), "{ctx}: scope mismatch");
            } else {
                let err = res.unwrap_err();
                assert_eq!(
                    err.code, "UNKNOWN_MEMORY",
                    "{ctx}: hidden/dead doc {} got {err}",
                    doc.id
                );
            }
        }

        fn op_unit(&mut self, actor: usize, ctx: &str) {
            if self.docs.is_empty() {
                return;
            }
            let doc = &self.docs[self.rng.below(self.docs.len())];
            let res = self.backends[actor].unit(&doc.id, &self.signal);
            match doc.status {
                DocStatus::Alive => {
                    let unit = res.unwrap_or_else(|e| panic!("{ctx}: unit failed: {e}"));
                    assert_eq!(unit.at("state").as_str(), Some("active"), "{ctx}: active unit state");
                    assert!(!string_array(unit.get("tags")).is_empty(), "{ctx}: unit tags empty");
                }
                DocStatus::Falsified => {
                    let unit = res.unwrap_or_else(|e| panic!("{ctx}: falsified unit failed: {e}"));
                    assert_eq!(unit.at("state").as_str(), Some("invalidated"), "{ctx}: invalidated unit state");
                }
                DocStatus::Deleted => {
                    assert_eq!(res, Err("UNKNOWN_MEMORY".into()), "{ctx}: deleted unit must miss");
                }
            }
        }

        fn op_reflect(&mut self, actor: usize, ctx: &str) {
            let query = if !self.docs.is_empty() && self.rng.below(3) != 0 {
                self.docs[self.rng.below(self.docs.len())].token.clone()
            } else {
                "nonexistentfuzztoken".to_string()
            };
            let scope = [None, Some("project"), Some("global")][self.rng.below(3)];
            let text = reflect_text(&self.services[actor], &query, scope, &self.signal);
            self.assert_no_leaks(actor, &text, ctx);

            let cap_tokens = [64u64, 128, 256][self.rng.below(3)];
            let raw = self.backends[actor]
                .reflect(
                    &json!({
                        "query": query,
                        "tags": self.backends[actor].scope_tags().at("project"),
                        "tags_match": "any_strict",
                        "max_tokens": cap_tokens
                    }),
                    &self.signal,
                )
                .unwrap_or_else(|e| panic!("{ctx}: backend reflect failed: {e}"));
            let raw_text = raw.at("text").as_str().unwrap();
            assert!(
                raw_text.len() <= (cap_tokens as usize) * 4,
                "{ctx}: exceeded max_tokens"
            );
        }

        fn op_recall(&mut self, actor: usize, ctx: &str) {
            if self.docs.is_empty() {
                return;
            }
            let doc = &self.docs[self.rng.below(self.docs.len())];
            let scope_tags = self.backends[actor].scope_tags();
            let tag = scope_tags.at("project").idx(0).as_str().unwrap();
            for hit in recall_exact(&self.backends[actor], &doc.token, tag, &self.signal) {
                self.assert_no_leaks(actor, hit.at("text").as_str().unwrap_or_default(), ctx);
            }
        }

        fn op_delete_or_curate(&mut self, actor: usize, ctx: &str) {
            let candidates: Vec<usize> = self
                .docs
                .iter()
                .enumerate()
                .filter(|(_, d)| d.status == DocStatus::Alive && !d.l2_only)
                .map(|(i, _)| i)
                .collect();
            if candidates.is_empty() {
                return;
            }
            let idx = candidates[self.rng.below(candidates.len())];
            let id = self.docs[idx].id.clone();
            if self.rng.below(2) == 0 {
                self.backends[actor].delete(&id, &self.signal).unwrap();
                self.docs[idx].status = DocStatus::Deleted;
            } else {
                self.backends[actor]
                    .curate(&id, &json!({"state": "invalidated", "reason": "fuzz"}), &self.signal)
                    .unwrap();
                self.docs[idx].status = DocStatus::Falsified;
            }
            assert_eq!(
                self.backends[actor].get(&id, &self.signal),
                Err("UNKNOWN_MEMORY".into()),
                "{ctx}: deleted/falsified doc must immediately return UNKNOWN_MEMORY"
            );
        }

        fn run_step(&mut self, step: usize) {
            let actor = self.rng.below(2);
            let op = self.rng.below(10);
            let ctx = format!("seed={} step={step} actor={actor} op={op}", self.seed);
            match op {
                0 => self.op_retain(actor, &ctx),
                1 => self.op_propose(actor, &ctx),
                2 => self.op_import(step),
                3 | 4 => self.op_get(actor, &ctx),
                5 => self.op_unit(actor, &ctx),
                6 | 7 => self.op_reflect(actor, &ctx),
                8 => self.op_recall(actor, &ctx),
                _ => self.op_delete_or_curate(actor, &ctx),
            }
        }
    }

    #[test]
    fn stateful_property_fuzzer_memory_log_get_and_reflect() {
        const SEEDS: u64 = 50;
        const OPS_PER_SEED: usize = 220;
        let mut total_ops = 0usize;

        for seed in 0..SEEDS {
            let dir = tempdir().unwrap();
            let mut world = FuzzWorld::new(dir.path(), seed);
            for step in 0..OPS_PER_SEED {
                total_ops += 1;
                world.run_step(step);
            }
        }
        assert!(total_ops >= 10_000, "fuzzer must run at least 10,000 ops");
    }
}
