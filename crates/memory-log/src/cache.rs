use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{BeliefStatus, CacheEntry, EventRef, Result};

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
            status: BeliefStatus::Confirmed,
            confidence: 1.0,
            last_confirmed_ms: Some(now_ms),
            supersedes: None,
            contradicts: Vec::new(),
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
        if !entry.status.is_active() {
            return Ok(None);
        }

        entry.access_count += 1;
        let cloned = entry.clone();
        self.persist()?;
        Ok(Some(cloned))
    }

    pub(crate) fn peek(&self, key: &str) -> Option<CacheEntry> {
        self.entries.get(key).cloned()
    }

    pub(crate) fn confirm(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(None);
        };
        entry.status = BeliefStatus::Confirmed;
        entry.last_confirmed_ms = Some(now_ms);
        entry.updated_ms = now_ms;
        let cloned = entry.clone();
        self.persist()?;
        Ok(Some(cloned))
    }

    pub(crate) fn falsify(&mut self, key: &str, now_ms: i64) -> Result<Option<CacheEntry>> {
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(None);
        };
        entry.status = BeliefStatus::Falsified;
        entry.updated_ms = now_ms;
        let cloned = entry.clone();
        self.persist()?;
        Ok(Some(cloned))
    }

    pub(crate) fn supersede(
        &mut self,
        old_key: &str,
        new_key: impl Into<String>,
        value: Value,
        citations: Vec<EventRef>,
        now_ms: i64,
    ) -> Result<CacheEntry> {
        let new_key = new_key.into();
        let prev_cite = self.entries.get(old_key).and_then(|old| old.citations.first().cloned());
        if old_key != new_key
            && let Some(old) = self.entries.get_mut(old_key)
        {
            old.status = BeliefStatus::Superseded;
            old.updated_ms = now_ms;
        }
        let mut entry = self.put_unflushed(new_key, value, citations, now_ms, None);
        entry.supersedes = prev_cite;
        self.entries.insert(entry.key.clone(), entry.clone());
        self.persist()?;
        Ok(entry)
    }

    pub(crate) fn mark_conflict(&mut self, key_a: &str, key_b: &str, now_ms: i64) -> Result<bool> {
        if !self.entries.contains_key(key_a) || !self.entries.contains_key(key_b) {
            return Ok(false);
        }
        if let Some(left) = self.entries.get_mut(key_a) {
            left.status = BeliefStatus::Contested;
            left.updated_ms = now_ms;
            if !left.contradicts.iter().any(|k| k == key_b) {
                left.contradicts.push(key_b.to_string());
            }
        }
        if let Some(right) = self.entries.get_mut(key_b) {
            right.status = BeliefStatus::Contested;
            right.updated_ms = now_ms;
            if !right.contradicts.iter().any(|k| k == key_a) {
                right.contradicts.push(key_a.to_string());
            }
        }
        self.persist()?;
        Ok(true)
    }

    pub(crate) fn all_entries(&self) -> Vec<CacheEntry> {
        self.entries.values().cloned().collect()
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
            .filter(|entry| entry.status.is_active() && !is_expired(entry, now_ms))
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
