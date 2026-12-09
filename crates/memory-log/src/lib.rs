//! Pure-Rust three-tier agent memory over an immutable event log:
//! - **L0 (`cache.json`)**: materialized hot cache with L2 event citations and TTL/citation invalidation.
//! - **L1 (BM25 over the on-disk `index.v2` snapshot plus an in-memory delta, `manifest.json`)**: full-text search with
//!   high-scent snippets and session directory.
//! - **L2 (`sessions/<id>.jsonl` + `<id>.idx`)**: lossless append-only event log with O(1) sequence-range reads.

mod cache;
mod index;
mod index_store;
mod log;
mod types;

use std::fs;
use std::path::Path;

use regex::Regex;
use serde_json::Value;

use crate::cache::HotCache;
use crate::index::SearchIndex;
use crate::log::EventLog;

pub use crate::types::{BeliefStatus, CacheEntry, Error, Event, EventFilter, EventRef, Result};
pub use crate::types::{MatchedEvent, NewEvent, SearchHit, SessionSummary};

/// Three-tier memory store combining L0 hot cache, L1 BM25 index, and L2 immutable event log.
pub struct MemoryStore {
    cache: HotCache,
    index: SearchIndex,
    log: EventLog,
    indexed: bool,
}

impl MemoryStore {
    /// Opens or initializes a memory store under `root`, rebuilding the L1 index eagerly.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let mut store = Self::open_lazy(root)?;
        store.ensure_indexed()?;
        Ok(store)
    }

    /// Opens L0 cache and L2 event log immediately, deferring L1 BM25 indexing until first search.
    pub fn open_lazy(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;

        let log = EventLog::open(root)?;
        let cache = HotCache::open(root)?;
        let index = SearchIndex::open(root)?;

        Ok(Self {
            cache,
            index,
            log,
            indexed: false,
        })
    }

    /// Ensures the L1 BM25 index is populated from the persisted `index.v2` snapshot + any newly appended L2 events.
    pub fn ensure_indexed(&mut self) -> Result<()> {
        if self.indexed {
            return Ok(());
        }
        let loaded = self.index.load_snapshot()?;
        let mut dirty = !loaded;

        for session_id in self.log.list_session_ids()? {
            let total = self.log.event_count(&session_id)?;
            let done = self.index.watermark(&session_id);
            if total <= done {
                continue;
            }
            for event in self.log.read_range(&session_id, done, total - 1)? {
                self.index.index_event(&session_id, &event);
            }
            dirty = true;
        }

        if dirty {
            self.index.save_and_adopt_snapshot()?;
        }
        self.indexed = true;
        Ok(())
    }

    /// Persists the L1 BM25 index snapshot (`index.v2`) atomically to disk.
    pub fn save_index(&self) -> Result<()> {
        self.index.save_snapshot()
    }

    /// Appends an immutable event to L2 and indexes it in L1 when loaded.
    pub fn append(&mut self, session_id: &str, event: NewEvent) -> Result<Event> {
        let stored = self.log.append(session_id, event)?;
        if self.indexed {
            self.index.index_event(session_id, &stored);
        }
        Ok(stored)
    }

    /// Appends a batch of immutable events to L2 in one buffered write and indexes them when loaded.
    pub fn append_batch(&mut self, session_id: &str, events: Vec<NewEvent>) -> Result<Vec<Event>> {
        let stored = self.log.append_batch(session_id, events)?;
        if self.indexed {
            for event in &stored {
                self.index.index_event(session_id, event);
            }
        }
        Ok(stored)
    }

    /// Returns whether `session_id` already has an L2 log file.
    pub fn has_session(&self, session_id: &str) -> Result<bool> {
        self.log.has_session(session_id)
    }

    /// Attaches an optional L1 episode summary pointer to a session.
    pub fn set_session_summary(&mut self, session_id: &str, summary: impl Into<String>) -> Result<()> {
        log::validate_session_id(session_id)?;
        self.index.set_session_summary(session_id, summary.into())
    }

    /// L0: inserts or updates a materialized cache entry backed by L2 citations.
    pub fn cache_put(
        &mut self,
        key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
        expires_ms: Option<i64>,
    ) -> Result<CacheEntry> {
        self.cache.put(key, value, citations, now_ms, expires_ms)
    }

    /// L0: reads an active cache entry and increments its access count.
    pub fn cache_get(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        self.cache.get(key, now_ms)
    }

    /// L0: removes a cache entry by key.
    pub fn cache_invalidate_key(&mut self, key: &str) -> Result<bool> {
        self.cache.invalidate_key(key)
    }

    /// L0: removes all cache entries citing a specific L2 event.
    pub fn cache_invalidate_citing(&mut self, target: &EventRef) -> Result<usize> {
        self.cache.invalidate_citing(target)
    }

    /// L0: removes all cache entries citing any event in `session_id`.
    pub fn cache_invalidate_session(&mut self, session_id: &str) -> Result<usize> {
        self.cache.invalidate_session(session_id)
    }

    /// L0: drops expired cache entries.
    pub fn cache_prune_expired(&mut self, now_ms: i64) -> Result<usize> {
        self.cache.prune_expired(now_ms)
    }

    /// L0: returns the top `limit` active entries ordered by access frequency (0-hop context view).
    #[must_use]
    pub fn hot_cache(&self, now_ms: i64, limit: usize) -> Vec<CacheEntry> {
        self.cache.hot_entries(now_ms, limit)
    }

    /// L0: reads an entry without mutating access count (including falsified/superseded entries).
    #[must_use]
    pub fn cache_peek(&self, key: &str) -> Option<CacheEntry> {
        self.cache.peek(key)
    }

    /// L0: marks an entry as confirmed at `now_ms`.
    pub fn cache_confirm(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        self.cache.confirm(key, now_ms)
    }

    /// L0: marks an entry as falsified (excluded from active hot cache).
    pub fn cache_falsify(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        self.cache.falsify(key, now_ms)
    }

    /// L0: supersedes `old_key` with a new or updated belief entry.
    pub fn cache_supersede(
        &mut self,
        old_key: &str,
        new_key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
    ) -> Result<CacheEntry> {
        self.cache.supersede(old_key, new_key, value, citations, now_ms)
    }

    /// L0: marks two entries as mutually contested.
    pub fn cache_mark_conflict(&mut self, key_a: &str, key_b: &str, now_ms: i64) -> Result<bool> {
        self.cache.mark_conflict(key_a, key_b, now_ms)
    }

    /// L0: returns all entries (active and historical).
    #[must_use]
    pub fn cache_all(&self) -> Vec<CacheEntry> {
        self.cache.all_entries()
    }

    /// L1: lists sessions with timestamps, event counts, and optional summaries.
    #[must_use]
    pub fn sessions_list(&self, from_ts_ms: Option<i64>, to_ts_ms: Option<i64>) -> Vec<SessionSummary> {
        self.index.list_sessions(from_ts_ms, to_ts_ms)
    }

    /// L1: BM25 full-text search returning ranked high-scent snippets pointing into L2.
    #[must_use]
    pub fn sessions_search(&self, query: &str, session_id: Option<&str>, limit: usize) -> Vec<SearchHit> {
        self.index.search(&self.log, query, session_id, limit)
    }

    /// L2: reads a verbatim inclusive window `[from_seq..=to_seq]` from a session log.
    pub fn sessions_read(&self, session_id: &str, from_seq: u64, to_seq: u64) -> Result<Vec<Event>> {
        self.log.read_range(session_id, from_seq, to_seq)
    }

    /// L2: structured filter across one or all sessions (role, kind, substring, regex, seq/ts bounds).
    pub fn sessions_filter(&self, filter: &EventFilter) -> Result<Vec<MatchedEvent>> {
        let compiled_regex = filter.regex.as_deref().map(Regex::new).transpose()?;
        let needle = filter.contains.as_deref().map(str::to_lowercase);

        let session_ids = match filter.session_id.as_deref() {
            Some(session_id) => {
                log::validate_session_id(session_id)?;
                vec![session_id.to_string()]
            }
            None => self.log.list_session_ids()?,
        };

        let mut matches = Vec::new();
        for session_id in session_ids {
            self.collect_session_matches(
                &session_id,
                filter,
                needle.as_deref(),
                compiled_regex.as_ref(),
                &mut matches,
            )?;
            if filter.limit.is_some_and(|cap| matches.len() >= cap) {
                break;
            }
        }

        Ok(matches)
    }

    fn collect_session_matches(
        &self,
        session_id: &str,
        filter: &EventFilter,
        needle: Option<&str>,
        compiled_regex: Option<&Regex>,
        matches: &mut Vec<MatchedEvent>,
    ) -> Result<()> {
        let events = match (filter.from_seq, filter.to_seq) {
            (Some(from_seq), Some(to_seq)) => self.log.read_range(session_id, from_seq, to_seq)?,
            _ => self.log.read_session(session_id)?,
        };

        for event in events {
            if !matches_filter(&event, filter, needle, compiled_regex) {
                continue;
            }
            matches.push(MatchedEvent {
                session_id: session_id.to_string(),
                event,
            });
            if filter.limit.is_some_and(|cap| matches.len() >= cap) {
                break;
            }
        }
        Ok(())
    }
}

fn matches_filter(
    event: &Event,
    filter: &EventFilter,
    needle_lower: Option<&str>,
    compiled_regex: Option<&Regex>,
) -> bool {
    if filter.role.as_deref().is_some_and(|role| event.role != role) {
        return false;
    }
    if filter.kind.as_deref().is_some_and(|kind| event.kind != kind) {
        return false;
    }
    if filter.from_seq.is_some_and(|min_seq| event.seq < min_seq) {
        return false;
    }
    if filter.to_seq.is_some_and(|max_seq| event.seq > max_seq) {
        return false;
    }
    if filter.from_ts_ms.is_some_and(|min_ts| event.ts_ms < min_ts) {
        return false;
    }
    if filter.to_ts_ms.is_some_and(|max_ts| event.ts_ms > max_ts) {
        return false;
    }
    if needle_lower.is_some_and(|needle| !event.text.to_lowercase().contains(needle)) {
        return false;
    }
    if compiled_regex.is_some_and(|pattern| !pattern.is_match(&event.text)) {
        return false;
    }
    true
}

/// Write-only streaming handle for bulk imports into L2, L1 manifest, and L0 cache.
pub struct BulkWriter {
    cache: HotCache,
    index: SearchIndex,
    log: EventLog,
}

impl BulkWriter {
    /// Opens or initializes a store for fast bulk writing without building the in-memory BM25 index.
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        fs::create_dir_all(root)?;
        Ok(Self {
            cache: HotCache::open(root)?,
            index: SearchIndex::open(root)?,
            log: EventLog::open(root)?,
        })
    }

    pub fn has_session(&self, session_id: &str) -> Result<bool> {
        self.log.has_session(session_id)
    }

    pub fn append_batch(&self, session_id: &str, events: Vec<NewEvent>) -> Result<Vec<Event>> {
        self.log.append_batch(session_id, events)
    }

    pub fn set_session_summary(&mut self, session_id: &str, summary: impl Into<String>) -> Result<()> {
        log::validate_session_id(session_id)?;
        self.index.set_session_summary_unflushed(session_id, summary.into());
        Ok(())
    }

    pub fn cache_put(
        &mut self,
        key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
        expires_ms: Option<i64>,
    ) -> CacheEntry {
        self.cache.put_unflushed(key, value, citations, now_ms, expires_ms)
    }

    /// Flushes L0 `cache.json` and L1 `manifest.json` atomically to disk.
    pub fn flush(&self) -> Result<()> {
        self.cache.flush()?;
        self.index.flush_manifest()?;
        Ok(())
    }
}
