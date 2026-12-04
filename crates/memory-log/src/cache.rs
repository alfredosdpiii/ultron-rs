use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{CacheEntry, EventRef, Result};

#[derive(Debug, Default, Serialize, Deserialize)]
struct CacheFile {
    entries: HashMap<String, CacheEntry>,
}

/// L0 hot cache: materialized views with L2 event citations and explicit invalidation.
pub(crate) struct HotCache {
    path: PathBuf,
    entries: HashMap<String, CacheEntry>,
}

impl HotCache {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let path = root.join("cache.json");
        let entries = if path.is_file() {
            let bytes = fs::read(&path)?;
            let parsed: CacheFile = serde_json::from_slice(&bytes)?;
            parsed.entries
        } else {
            HashMap::new()
        };

        Ok(Self { path, entries })
    }

    pub(crate) fn put_unflushed(
        &mut self,
        key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
        expires_ms: Option<i64>,
    ) -> CacheEntry {
        let key = key.into();
        let prev_access = self.entries.get(&key).map_or(0, |entry| entry.access_count);

        let entry = CacheEntry {
            key: key.clone(),
            value,
            citations,
            updated_ms: now_ms,
            expires_ms,
            access_count: prev_access,
        };

        self.entries.insert(key, entry.clone());
        entry
    }

    pub(crate) fn put(
        &mut self,
        key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
        expires_ms: Option<i64>,
    ) -> Result<CacheEntry> {
        let entry = self.put_unflushed(key, value, citations, now_ms, expires_ms);
        self.persist()?;
        Ok(entry)
    }

    pub(crate) fn flush(&self) -> Result<()> {
        self.persist()
    }

    pub(crate) fn get(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(None);
        };
        if is_expired(entry, now_ms) {
            self.entries.remove(key);
            self.persist()?;
            return Ok(None);
        }

        entry.access_count += 1;
        let cloned = entry.clone();
        self.persist()?;
        Ok(Some(cloned))
    }

    pub(crate) fn invalidate_key(&mut self, key: &str) -> Result<bool> {
        let removed = self.entries.remove(key).is_some();
        if removed {
            self.persist()?;
        }
        Ok(removed)
    }

    pub(crate) fn invalidate_citing(&mut self, target: &EventRef) -> Result<usize> {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| !entry.citations.iter().any(|cite| cite == target));
        let removed = before - self.entries.len();
        if removed > 0 {
            self.persist()?;
        }
        Ok(removed)
    }

    pub(crate) fn invalidate_session(&mut self, session_id: &str) -> Result<usize> {
        let before = self.entries.len();
        self.entries
            .retain(|_, entry| !entry.citations.iter().any(|cite| cite.session_id == session_id));
        let removed = before - self.entries.len();
        if removed > 0 {
            self.persist()?;
        }
        Ok(removed)
    }

    pub(crate) fn prune_expired(&mut self, now_ms: i64) -> Result<usize> {
        let before = self.entries.len();
        self.entries.retain(|_, entry| !is_expired(entry, now_ms));
        let removed = before - self.entries.len();
        if removed > 0 {
            self.persist()?;
        }
        Ok(removed)
    }

    pub(crate) fn hot_entries(&self, now_ms: i64, limit: usize) -> Vec<CacheEntry> {
        let mut active: Vec<CacheEntry> = self
            .entries
            .values()
            .filter(|entry| !is_expired(entry, now_ms))
            .cloned()
            .collect();

        active.sort_by(|left, right| {
            right
                .access_count
                .cmp(&left.access_count)
                .then_with(|| right.updated_ms.cmp(&left.updated_ms))
                .then_with(|| left.key.cmp(&right.key))
        });
        active.truncate(limit);
        active
    }

    fn persist(&self) -> Result<()> {
        let file = CacheFile {
            entries: self.entries.clone(),
        };
        let encoded = serde_json::to_vec_pretty(&file)?;
        jsrt::fs::atomic_write(&self.path, &encoded)?;
        Ok(())
    }
}

fn is_expired(entry: &CacheEntry, now_ms: i64) -> bool {
    entry.expires_ms.is_some_and(|deadline| now_ms >= deadline)
}
