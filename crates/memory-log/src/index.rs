use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use ultron_json::{
    expect_object, to_json_string_pretty, JsonDecode, JsonDecodeError, JsonEncode, JsonMap,
    JsonValue,
};

use crate::index_store::{self, Snapshot};
use crate::log::{EventLog, SessionLogReader};
use crate::types::{decode_json_bytes, Event, Result, SearchHit, SessionSummary};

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

/// Everything scoring and listing need besides postings: small enough to keep in every worker's heap.
#[derive(Default)]
pub(crate) struct Directory {
    pub(crate) session_names: Vec<String>,
    pub(crate) session_ids: HashMap<String, u32>,
    pub(crate) watermarks: Vec<u64>,
    pub(crate) docs: Vec<IndexedDoc>,
    pub(crate) sessions: HashMap<String, SessionSummary>,
    pub(crate) tombstoned_docs: HashSet<String>,
    pub(crate) total_tokens: u64,
}

#[derive(Debug, Default)]
struct ManifestFile {
    summaries: HashMap<String, String>,
}

impl JsonEncode for ManifestFile {
    fn to_json(&self) -> JsonValue {
        let mut summaries = JsonMap::new();
        for (key, summary) in &self.summaries {
            summaries.insert(key.clone(), summary.to_json());
        }
        let mut root = JsonMap::new();
        root.insert(String::from("summaries"), JsonValue::Object(summaries));
        JsonValue::Object(root)
    }
}

impl JsonDecode for ManifestFile {
    fn from_json(value: &JsonValue) -> std::result::Result<Self, JsonDecodeError> {
        let root = expect_object(value)?;
        let summaries_val = root
            .get("summaries")
            .ok_or_else(|| JsonDecodeError::new("missing required field 'summaries'"))?;
        let object = expect_object(summaries_val)?;
        let mut summaries = HashMap::with_capacity(object.len());
        for (key, summary) in object.iter() {
            summaries.insert(key.clone(), String::from_json(summary)?);
        }
        Ok(Self { summaries })
    }
}

/// L1 BM25 index: postings of saved docs stay in the on-disk `index.v2` snapshot, postings of docs indexed since live
/// in `delta`; doc ids continue across both (compact: fetches hit text from L2).
pub(crate) struct SearchIndex {
    manifest_path: PathBuf,
    snapshot_path: PathBuf,
    legacy_path: PathBuf,
    dir: Directory,
    snapshot: Option<Snapshot>,
    delta: HashMap<String, Vec<Posting>>,
    custom_summaries: HashMap<String, String>,
}

impl SearchIndex {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let manifest_path = root.join("manifest.json");
        let custom_summaries = load_manifest(&manifest_path)?;

        Ok(Self {
            manifest_path,
            snapshot_path: root.join("index.v2"),
            legacy_path: root.join("index.bin"),
            dir: Directory::default(),
            snapshot: None,
            delta: HashMap::new(),
            custom_summaries,
        })
    }

    pub(crate) fn load_snapshot(&mut self) -> Result<bool> {
        let loaded = match Snapshot::open(&self.snapshot_path, &self.custom_summaries) {
            Some(found) => Some(found),
            None => index_store::import_legacy(
                &self.legacy_path,
                &self.snapshot_path,
                &self.custom_summaries,
            )?,
        };
        let Some((dir, snapshot)) = loaded else {
            return Ok(false);
        };
        self.dir = dir;
        self.snapshot = Some(snapshot);
        self.delta.clear();
        Ok(true)
    }

    /// Writes snapshot plus delta as a new `index.v2` while this handle keeps reading the one it has.
    pub(crate) fn save_snapshot(&self) -> Result<()> {
        index_store::save(&self.snapshot_path, &self.dir, self.snapshot.as_ref(), &self.delta).map(drop)
    }

    /// Like `save_snapshot`, then reads postings from the new file and drops the delta.
    pub(crate) fn save_and_adopt_snapshot(&mut self) -> Result<()> {
        let snapshot = index_store::save(
            &self.snapshot_path,
            &self.dir,
            self.snapshot.as_ref(),
            &self.delta,
        )?;
        self.snapshot = Some(snapshot);
        self.delta = HashMap::new();
        Ok(())
    }

    pub(crate) fn watermark(&self, session_id: &str) -> u64 {
        self.dir
            .session_ids
            .get(session_id)
            .and_then(|&idx| self.dir.watermarks.get(idx as usize).copied())
            .unwrap_or(0)
    }

    pub(crate) fn index_event(&mut self, session_id: &str, event: &Event) {
        let session_idx = self.intern_session(session_id);
        let next_watermark = event.seq.saturating_add(1);
        if let Some(slot) = self.dir.watermarks.get_mut(session_idx as usize) {
            *slot = (*slot).max(next_watermark);
        }

        if let Some(doc_id) = event.meta.get("document_id").and_then(|val| val.as_str()) {
            if event.kind == "tombstone" {
                self.dir.tombstoned_docs.insert(doc_id.to_string());
                self.update_session_summary(session_id, event.ts_ms);
                return;
            }
            self.dir.tombstoned_docs.remove(doc_id);
        }
        if event.kind == "tombstone" {
            self.update_session_summary(session_id, event.ts_ms);
            return;
        }

        let tokens = tokenize(&event.text);
        let token_count = u32::try_from(tokens.len()).unwrap_or(u32::MAX);
        let doc_id = u32::try_from(self.dir.docs.len()).unwrap_or(u32::MAX);

        let mut freqs: HashMap<String, u16> = HashMap::new();
        for token in tokens {
            let entry = freqs.entry(token).or_insert(0);
            *entry = entry.saturating_add(1);
        }

        for (term, term_freq) in freqs {
            self.delta.entry(term).or_default().push(Posting { doc_id, term_freq });
        }

        self.dir.total_tokens += u64::from(token_count);
        self.dir.docs.push(IndexedDoc {
            session_idx,
            seq: event.seq,
            token_count,
        });

        self.update_session_summary(session_id, event.ts_ms);
    }

    pub(crate) fn set_session_summary_unflushed(&mut self, session_id: &str, summary: String) {
        if let Some(entry) = self.dir.sessions.get_mut(session_id) {
            entry.summary = Some(summary.clone());
        }

        self.custom_summaries.insert(session_id.to_string(), summary);
    }

    pub(crate) fn flush_manifest(&self) -> Result<()> {
        let file = ManifestFile {
            summaries: self.custom_summaries.clone(),
        };
        let encoded = to_json_string_pretty(&file);
        jsrt::fs::atomic_write(&self.manifest_path, encoded.as_bytes())?;
        Ok(())
    }

    pub(crate) fn set_session_summary(&mut self, session_id: &str, summary: String) -> Result<()> {
        self.set_session_summary_unflushed(session_id, summary);
        self.flush_manifest()
    }

    pub(crate) fn list_sessions(&self, from_ms: Option<i64>, to_ms: Option<i64>) -> Vec<SessionSummary> {
        let mut results: Vec<SessionSummary> = self
            .dir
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
        if query_terms.is_empty() || self.dir.docs.is_empty() || limit == 0 {
            return Vec::new();
        }

        let target_session = match scope {
            Some(name) => match self.dir.session_ids.get(name).copied() {
                Some(idx) => Some(idx),
                None => return Vec::new(),
            },
            None => None,
        };

        let doc_count = self.dir.docs.len() as f64;
        let avg_len = (self.dir.total_tokens as f64 / doc_count).max(1.0);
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

        let mut cache = HitReaderCache::new(log);
        ranked
            .into_iter()
            .filter_map(|(doc_id, score)| self.build_hit(&mut cache, doc_id, score, &query_terms))
            .collect()
    }

    fn intern_session(&mut self, session_id: &str) -> u32 {
        let dir = &mut self.dir;
        if let Some(&idx) = dir.session_ids.get(session_id) {
            return idx;
        }
        let idx = u32::try_from(dir.session_names.len()).unwrap_or(u32::MAX);
        dir.session_names.push(session_id.to_string());
        dir.watermarks.push(0);
        dir.session_ids.insert(session_id.to_string(), idx);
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
        let stored = self
            .snapshot
            .as_ref()
            .map_or_else(Vec::new, |snapshot| snapshot.postings(term));
        let fresh = self.delta.get(term).map_or(&[][..], Vec::as_slice);
        if stored.is_empty() && fresh.is_empty() {
            return;
        }
        let df = (stored.len() + fresh.len()) as f64;
        let idf = ((doc_count - df + 0.5) / (df + 0.5) + 1.0).ln();

        for posting in stored.iter().chain(fresh) {
            let Some(doc) = self.dir.docs.get(posting.doc_id as usize) else {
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

    fn build_hit(
        &self,
        cache: &mut HitReaderCache<'_>,
        doc_id: u32,
        score: f64,
        terms: &[String],
    ) -> Option<SearchHit> {
        let doc = self.dir.docs.get(doc_id as usize)?;
        let session_id = self.dir.session_names.get(doc.session_idx as usize)?;
        let event = cache.read(doc.session_idx, session_id, doc.seq)?;
        if event
            .meta
            .get("document_id")
            .and_then(|val| val.as_str())
            .is_some_and(|id| self.dir.tombstoned_docs.contains(id))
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
        self.dir
            .sessions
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
    let parsed: ManifestFile = decode_json_bytes(&bytes)?;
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

struct HitReaderCache<'a> {
    log: &'a EventLog,
    readers: HashMap<u32, Option<SessionLogReader>>,
    buf: Vec<u8>,
}

impl<'a> HitReaderCache<'a> {
    fn new(log: &'a EventLog) -> Self {
        Self {
            log,
            readers: HashMap::new(),
            buf: Vec::with_capacity(512),
        }
    }

    fn read(&mut self, session_idx: u32, session_id: &str, seq: u64) -> Option<Event> {
        let slot = self
            .readers
            .entry(session_idx)
            .or_insert_with(|| self.log.open_session_reader(session_id).ok().flatten());
        if let Some(reader) = slot.as_mut() {
            match reader.read_event_into(session_id, seq, &mut self.buf) {
                Ok(ev) => return ev,
                Err(_) => *slot = None,
            }
        }
        self.log.read_range(session_id, seq, seq).ok()?.into_iter().next()
    }
}
