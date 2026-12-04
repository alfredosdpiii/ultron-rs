//! Pure-Rust local `MemoryBackend` backed by `ultron-memory-log` (L0 hot cache, L1 BM25 index, L2 JSONL event log).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use kernel::Signal;
use kernel_apis::MemoryBackend;
use kernel_apis::memory::{ErrorCode, worker_scope_tags};
use memory_log::{CacheEntry, EventRef, MemoryStore, NewEvent, SearchHit};
use serde_json::{Map, Value, json};

const MEMORY_SESSION_ID: &str = "ultron-memory";
const RECALL_LIMIT: usize = 24;
const L0_LIMIT: usize = 12;

fn store_pool() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<MemoryStore>>>> {
    static POOL: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<MemoryStore>>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn shared_store(root: &Path) -> Result<Arc<Mutex<MemoryStore>>, String> {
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

/// Local `MemoryBackend` using `MemoryStore` (L0 hot cache + lazy L1 BM25 + L2 immutable event log).
pub struct MemoryLogBackend {
    root: PathBuf,
    store: Arc<Mutex<MemoryStore>>,
    filters: Map<String, Value>,
}

impl MemoryLogBackend {
    /// Opens (or reuses the process-shared handle for) a `MemoryStore` at `root`.
    pub fn open(root: impl AsRef<Path>, scope_tags: Map<String, Value>) -> Result<Self, String> {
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
        let content = item["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| ErrorCode::InvalidInput.as_str().to_string())?;
        let doc_id = item["document_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or("unnamed");
        let update_mode = item["update_mode"].as_str().unwrap_or("replace");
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
}

impl MemoryBackend for MemoryLogBackend {
    fn namespace(&self) -> String {
        format!("memory-log://{}", self.root.display())
    }

    fn scope_tags(&self) -> Map<String, Value> {
        self.filters.clone()
    }

    fn supports(&self, call: &str) -> bool {
        matches!(call, "recall" | "retain" | "get" | "delete")
    }

    fn recall(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let query = request["query"].as_str().unwrap_or_default().trim();
        if query.is_empty() {
            return Ok(json!({"results": []}));
        }

        let want_world = wants_type(request, "world");
        let want_experience = wants_type(request, "experience");
        let now_ms = current_time_ms();

        let mut store = jsrt::sync::lock(&self.store);
        let mut results = Vec::new();
        let mut seen_ids = HashSet::new();

        if want_world {
            collect_l0_hits(&store, query, now_ms, &mut seen_ids, &mut results);
        }

        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        store
            .ensure_indexed()
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?;
        for hit in store.sessions_search(query, None, RECALL_LIMIT) {
            let is_memory = hit.role == "memory" || hit.session_id.starts_with("memorantado-");
            if (is_memory && !want_world) || (!is_memory && !want_experience) {
                continue;
            }
            let id = format!("{}:{}", hit.session_id, hit.seq);
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            results.push(search_hit_to_value(&hit, id, is_memory));
            if results.len() >= RECALL_LIMIT {
                break;
            }
        }

        Ok(json!({"results": results}))
    }

    fn retain(&self, request: &Value, signal: &Signal) -> Result<Value, String> {
        if signal.is_aborted() {
            return Err(ErrorCode::Aborted.as_str().to_string());
        }

        let items = request["items"]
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
        let entry = store
            .cache_get(document_id, now_ms)
            .map_err(|_| ErrorCode::StoreError.as_str().to_string())?
            .ok_or_else(|| ErrorCode::HttpError.as_str().to_string())?;

        let (text, tags, metadata) = unpack_cache_value(&entry.value);
        Ok(json!({
            "id": document_id,
            "original_text": text,
            "tags": tags,
            "document_metadata": metadata,
        }))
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
}

fn collect_l0_hits(
    store: &MemoryStore,
    query: &str,
    now_ms: i64,
    seen_ids: &mut HashSet<String>,
    results: &mut Vec<Value>,
) {
    let hot = store.hot_cache(now_ms, 2000);
    for (score, entry) in score_hot_cache(&hot, query, L0_LIMIT) {
        let hit = cache_entry_to_hit(&entry, score);
        if let Some(id) = hit["id"].as_str() {
            seen_ids.insert(id.to_string());
        }
        results.push(hit);
    }
}

fn wants_type(request: &Value, kind: &str) -> bool {
    request["types"]
        .as_array()
        .is_none_or(|types| types.iter().any(|item| item == kind))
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

fn cache_entry_to_hit(entry: &CacheEntry, score: f64) -> Value {
    let (text, tags, metadata) = unpack_cache_value(&entry.value);
    json!({
        "id": entry.key,
        "document_id": entry.key,
        "text": text,
        "type": "world",
        "score": score,
        "tags": tags,
        "metadata": metadata,
    })
}

fn search_hit_to_value(hit: &SearchHit, id: String, is_memory: bool) -> Value {
    let kind = if is_memory { "world" } else { "experience" };
    json!({
        "id": id,
        "document_id": hit.session_id,
        "text": hit.snippet,
        "type": kind,
        "score": hit.score,
        "tags": [],
        "metadata": {
            "session_id": hit.session_id,
            "seq": hit.seq,
            "role": hit.role,
            "kind": hit.kind,
        },
    })
}

fn unpack_cache_value(value: &Value) -> (String, Value, Value) {
    if let Some(text) = value.as_str() {
        return (text.to_string(), json!([]), json!({}));
    }
    let text = value["text"].as_str().unwrap_or_default().to_string();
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

fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| i64::try_from(dur.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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
        assert_eq!(retained["success"], true);
        assert_eq!(retained["async"], false);

        let got = backend.get("doc-1", &signal).unwrap();
        assert_eq!(
            got["original_text"],
            "The deploy server runs in Lisbon timezone Europe/Lisbon"
        );

        let recalled = backend
            .recall(&json!({"query": "Lisbon timezone", "types": ["world"]}), &signal)
            .unwrap();
        let results = recalled["results"].as_array().unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0]["document_id"], "doc-1");

        let deleted = backend.delete("doc-1", &signal).unwrap();
        assert_eq!(deleted["memory_units_deleted"], 1);
        assert!(backend.get("doc-1", &signal).is_err());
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
}
