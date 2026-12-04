use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::index_store::{self, IndexRef};
use crate::log::EventLog;
use crate::types::{Event, Result, SearchHit, SessionSummary};

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
const SNIPPET_RADIUS_CHARS: usize = 100;

#[derive(Debug, Clone, Copy)]
pub(crate) struct Posting {
    pub(crate) doc_id: u32,
    pub(crate) term_freq: u16,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IndexedDoc {
    pub(crate) session_idx: u32,
    pub(crate) seq: u64,
    pub(crate) token_count: u32,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ManifestFile {
    summaries: HashMap<String, String>,
}

/// L1 in-memory BM25 inverted index and session directory (compact: fetches hit text from L2).
pub(crate) struct SearchIndex {
    manifest_path: PathBuf,
    index_path: PathBuf,
    session_names: Vec<String>,
    session_ids: HashMap<String, u32>,
    watermarks: Vec<u64>,
    docs: Vec<IndexedDoc>,
    postings: HashMap<String, Vec<Posting>>,
    sessions: HashMap<String, SessionSummary>,
    custom_summaries: HashMap<String, String>,
    tombstoned_docs: HashSet<String>,
    total_tokens: u64,
}

impl SearchIndex {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let manifest_path = root.join("manifest.json");
        let index_path = root.join("index.bin");
        let custom_summaries = load_manifest(&manifest_path)?;

        Ok(Self {
            manifest_path,
            index_path,
            session_names: Vec::new(),
            session_ids: HashMap::new(),
            watermarks: Vec::new(),
            docs: Vec::new(),
            postings: HashMap::new(),
            sessions: HashMap::new(),
            custom_summaries,
            tombstoned_docs: HashSet::new(),
            total_tokens: 0,
        })
    }

    pub(crate) fn load_snapshot(&mut self) -> Result<bool> {
        let Some(snapshot) = index_store::load(&self.index_path, &self.custom_summaries)? else {
            return Ok(false);
        };
        self.session_ids.clear();
        for (idx, name) in snapshot.session_names.iter().enumerate() {
            let slot = u32::try_from(idx).unwrap_or(u32::MAX);
            self.session_ids.insert(name.clone(), slot);
        }
        self.session_names = snapshot.session_names;
        self.watermarks = snapshot.watermarks;
        self.sessions = snapshot.sessions;
        self.docs = snapshot.docs;
        self.tombstoned_docs = snapshot.tombstoned_docs;
        self.postings = snapshot.postings;
        self.total_tokens = snapshot.total_tokens;
        Ok(true)
    }

    pub(crate) fn save_snapshot(&self) -> Result<()> {
        let view = IndexRef {
            session_names: &self.session_names,
            watermarks: &self.watermarks,
            sessions: &self.sessions,
            docs: &self.docs,
            tombstoned_docs: &self.tombstoned_docs,
            postings: &self.postings,
            total_tokens: self.total_tokens,
        };
        index_store::save(&self.index_path, &view)
    }

    pub(crate) fn watermark(&self, session_id: &str) -> u64 {
        self.session_ids
            .get(session_id)
            .and_then(|&idx| self.watermarks.get(idx as usize).copied())
            .unwrap_or(0)
    }

    pub(crate) fn index_event(&mut self, session_id: &str, event: &Event) {
        let session_idx = self.intern_session(session_id);
        let next_watermark = event.seq.saturating_add(1);
        if let Some(slot) = self.watermarks.get_mut(session_idx as usize) {
            *slot = (*slot).max(next_watermark);
        }

        if let Some(doc_id) = event.meta.get("document_id").and_then(|val| val.as_str()) {
            if event.kind == "tombstone" {
                self.tombstoned_docs.insert(doc_id.to_string());
                self.update_session_summary(session_id, event.ts_ms);
                return;
            }
            self.tombstoned_docs.remove(doc_id);
        }
        if event.kind == "tombstone" {
            self.update_session_summary(session_id, event.ts_ms);
            return;
        }

        let tokens = tokenize(&event.text);
        let token_count = u32::try_from(tokens.len()).unwrap_or(u32::MAX);
        let doc_id = u32::try_from(self.docs.len()).unwrap_or(u32::MAX);

        let mut freqs: HashMap<String, u16> = HashMap::new();
        for token in tokens {
            let entry = freqs.entry(token).or_insert(0);
            *entry = entry.saturating_add(1);
        }

        for (term, term_freq) in freqs {
            self.postings
                .entry(term)
                .or_default()
                .push(Posting { doc_id, term_freq });
        }

        self.total_tokens += u64::from(token_count);
        self.docs.push(IndexedDoc {
            session_idx,
            seq: event.seq,
            token_count,
        });

        self.update_session_summary(session_id, event.ts_ms);
    }

    pub(crate) fn set_session_summary_unflushed(&mut self, session_id: &str, summary: String) {
        self.custom_summaries.insert(session_id.to_string(), summary.clone());
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.summary = Some(summary);
        }
    }

    pub(crate) fn flush_manifest(&self) -> Result<()> {
        let file = ManifestFile {
            summaries: self.custom_summaries.clone(),
        };
        let encoded = serde_json::to_vec_pretty(&file)?;
        jsrt::fs::atomic_write(&self.manifest_path, &encoded)?;
        Ok(())
    }

    pub(crate) fn set_session_summary(&mut self, session_id: &str, summary: String) -> Result<()> {
        self.set_session_summary_unflushed(session_id, summary);
        self.flush_manifest()
    }

    pub(crate) fn list_sessions(&self, from_ms: Option<i64>, to_ms: Option<i64>) -> Vec<SessionSummary> {
        let mut results: Vec<SessionSummary> = self
            .sessions
            .values()
            .filter(|summary| {
                from_ms.is_none_or(|min_ts| summary.ended_ms >= min_ts)
                    && to_ms.is_none_or(|max_ts| summary.started_ms <= max_ts)
            })
            .cloned()
            .collect();

        results.sort_by(|left, right| {
            right
                .ended_ms
                .cmp(&left.ended_ms)
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        results
    }

    pub(crate) fn search(
        &self,
        log: &EventLog,
        query: &str,
        scope: Option<&str>,
        limit: usize,
    ) -> Vec<SearchHit> {
        let query_terms = unique_terms(query);
        if query_terms.is_empty() || self.docs.is_empty() || limit == 0 {
            return Vec::new();
        }

        let target_session = match scope {
            Some(name) => match self.session_ids.get(name).copied() {
                Some(idx) => Some(idx),
                None => return Vec::new(),
            },
            None => None,
        };

        let doc_count = self.docs.len() as f64;
        let avg_len = (self.total_tokens as f64 / doc_count).max(1.0);
        let mut scores: HashMap<u32, f64> = HashMap::new();

        for term in &query_terms {
            self.score_term(term, target_session, doc_count, avg_len, &mut scores);
        }

        let mut ranked: Vec<(u32, f64)> = scores.into_iter().collect();
        ranked.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(Ordering::Equal)
                .then_with(|| left.0.cmp(&right.0))
        });
        ranked.truncate(limit);

        ranked
            .into_iter()
            .filter_map(|(doc_id, score)| self.build_hit(log, doc_id, score, &query_terms))
            .collect()
    }

    fn intern_session(&mut self, session_id: &str) -> u32 {
        if let Some(&idx) = self.session_ids.get(session_id) {
            return idx;
        }
        let idx = u32::try_from(self.session_names.len()).unwrap_or(u32::MAX);
        self.session_names.push(session_id.to_string());
        self.watermarks.push(0);
        self.session_ids.insert(session_id.to_string(), idx);
        idx
    }

    fn score_term(
        &self,
        term: &str,
        target_session: Option<u32>,
        doc_count: f64,
        avg_len: f64,
        scores: &mut HashMap<u32, f64>,
    ) {
        let Some(postings) = self.postings.get(term) else {
            return;
        };
        let df = postings.len() as f64;
        let idf = ((doc_count - df + 0.5) / (df + 0.5) + 1.0).ln();

        for posting in postings {
            let Some(doc) = self.docs.get(posting.doc_id as usize) else {
                continue;
            };
            if target_session.is_some_and(|wanted| doc.session_idx != wanted) {
                continue;
            }

            let tf = f64::from(posting.term_freq);
            let doc_len = f64::from(doc.token_count);
            let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (doc_len / avg_len));
            let term_score = idf * ((tf * (BM25_K1 + 1.0)) / denom);

            *scores.entry(posting.doc_id).or_insert(0.0) += term_score;
        }
    }

    fn build_hit(&self, log: &EventLog, doc_id: u32, score: f64, terms: &[String]) -> Option<SearchHit> {
        let doc = self.docs.get(doc_id as usize)?;
        let session_id = self.session_names.get(doc.session_idx as usize)?;
        let event = log.read_range(session_id, doc.seq, doc.seq).ok()?.into_iter().next()?;
        if event
            .meta
            .get("document_id")
            .and_then(|val| val.as_str())
            .is_some_and(|id| self.tombstoned_docs.contains(id))
        {
            return None;
        }

        Some(SearchHit {
            session_id: session_id.clone(),
            seq: event.seq,
            ts_ms: event.ts_ms,
            role: event.role,
            kind: event.kind,
            score,
            snippet: extract_snippet(&event.text, terms),
        })
    }

    fn update_session_summary(&mut self, session_id: &str, ts_ms: i64) {
        let custom = self.custom_summaries.get(session_id).cloned();
        self.sessions
            .entry(session_id.to_string())
            .and_modify(|entry| {
                entry.started_ms = entry.started_ms.min(ts_ms);
                entry.ended_ms = entry.ended_ms.max(ts_ms);
                entry.event_count += 1;
            })
            .or_insert_with(|| SessionSummary {
                session_id: session_id.to_string(),
                started_ms: ts_ms,
                ended_ms: ts_ms,
                event_count: 1,
                summary: custom,
            });
    }
}

fn load_manifest(path: &Path) -> Result<HashMap<String, String>> {
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let bytes = fs::read(path)?;
    let parsed: ManifestFile = serde_json::from_slice(&bytes)?;
    Ok(parsed.summaries)
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            for lower in ch.to_lowercase() {
                current.push(lower);
            }
        } else if !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }

    tokens
}

fn unique_terms(query: &str) -> Vec<String> {
    let mut seen = Vec::new();
    for term in tokenize(query) {
        if !seen.contains(&term) {
            seen.push(term);
        }
    }
    seen
}

fn extract_snippet(text: &str, query_terms: &[String]) -> String {
    let lowered = text.to_lowercase();
    let match_byte = query_terms
        .iter()
        .filter_map(|term| lowered.find(term))
        .min()
        .unwrap_or(0);

    let match_char = text.char_indices().take_while(|(idx, _)| *idx < match_byte).count();
    let total_chars = text.chars().count();

    let start_char = match_char.saturating_sub(SNIPPET_RADIUS_CHARS);
    let end_char = (match_char + SNIPPET_RADIUS_CHARS).min(total_chars);

    let slice: String = text.chars().skip(start_char).take(end_char - start_char).collect();

    let prefix = if start_char > 0 { "..." } else { "" };
    let suffix = if end_char < total_chars { "..." } else { "" };
    format!("{prefix}{}{suffix}", slice.trim())
}
