//! Differential test: the store's search must match a frozen copy of the original in-heap BM25 index.

#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;

use memory_log::{BulkWriter, Event, MemoryStore, NewEvent, SearchHit, SessionSummary};
use serde_json::{Map, Value};
use tempfile::tempdir;

/// In-memory mirror of the L2 log, so the reference never reads through the code under test.
#[derive(Default)]
struct MirrorLog {
    sessions: BTreeMap<String, Vec<Event>>,
}

impl MirrorLog {
    fn push(&mut self, session_id: &str, events: &[Event]) {
        self.sessions
            .entry(session_id.to_string())
            .or_default()
            .extend_from_slice(events);
    }

    fn event(&self, session_id: &str, seq: u64) -> Option<&Event> {
        self.sessions.get(session_id)?.get(usize::try_from(seq).ok()?)
    }
}

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;
const SNIPPET_RADIUS_CHARS: usize = 100;

#[derive(Clone, Copy)]
struct RefPosting {
    doc_id: u32,
    term_freq: u16,
}

#[derive(Clone, Copy)]
struct RefDoc {
    session_idx: u32,
    seq: u64,
    token_count: u32,
}

#[derive(Clone, Default)]
struct RefIndex {
    session_names: Vec<String>,
    session_ids: HashMap<String, u32>,
    watermarks: Vec<u64>,
    docs: Vec<RefDoc>,
    postings: HashMap<String, Vec<RefPosting>>,
    sessions: HashMap<String, SessionSummary>,
    tombstoned_docs: HashSet<String>,
    total_tokens: u64,
}

impl RefIndex {
    fn watermark(&self, session_id: &str) -> u64 {
        self.session_ids
            .get(session_id)
            .and_then(|&idx| self.watermarks.get(idx as usize).copied())
            .unwrap_or(0)
    }

    fn intern_session(&mut self, session_id: &str) -> u32 {
        if let Some(&idx) = self.session_ids.get(session_id) {
            return idx;
        }
        let idx = u32::try_from(self.session_names.len()).unwrap();
        self.session_names.push(session_id.to_string());
        self.watermarks.push(0);
        self.session_ids.insert(session_id.to_string(), idx);
        idx
    }

    fn index_event(&mut self, session_id: &str, event: &Event) {
        let session_idx = self.intern_session(session_id);
        let slot = &mut self.watermarks[session_idx as usize];
        *slot = (*slot).max(event.seq + 1);

        if let Some(doc_id) = event.meta.get("document_id").and_then(Value::as_str) {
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
        let token_count = u32::try_from(tokens.len()).unwrap();
        let doc_id = u32::try_from(self.docs.len()).unwrap();
        let mut freqs: HashMap<String, u16> = HashMap::new();
        for token in tokens {
            *freqs.entry(token).or_insert(0) += 1;
        }
        for (term, term_freq) in freqs {
            self.postings
                .entry(term)
                .or_default()
                .push(RefPosting { doc_id, term_freq });
        }
        self.total_tokens += u64::from(token_count);
        self.docs.push(RefDoc {
            session_idx,
            seq: event.seq,
            token_count,
        });
        self.update_session_summary(session_id, event.ts_ms);
    }

    fn update_session_summary(&mut self, session_id: &str, ts_ms: i64) {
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
                summary: None,
            });
    }

    fn list_sessions(&self) -> Vec<SessionSummary> {
        let mut out: Vec<SessionSummary> = self.sessions.values().cloned().collect();
        out.sort_by(|left, right| {
            right
                .ended_ms
                .cmp(&left.ended_ms)
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        out
    }

    fn search(&self, log: &MirrorLog, query: &str, scope: Option<&str>, limit: usize) -> Vec<SearchHit> {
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
        let mut ranked: Vec<(u32, f64)> = self.score(&query_terms, target_session).into_iter().collect();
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

    fn score(&self, query_terms: &[String], target_session: Option<u32>) -> HashMap<u32, f64> {
        let doc_count = self.docs.len() as f64;
        let avg_len = (self.total_tokens as f64 / doc_count).max(1.0);
        let mut scores: HashMap<u32, f64> = HashMap::new();
        for term in query_terms {
            let Some(postings) = self.postings.get(term) else {
                continue;
            };
            let df = postings.len() as f64;
            let idf = ((doc_count - df + 0.5) / (df + 0.5) + 1.0).ln();
            for posting in postings {
                let doc = self.docs[posting.doc_id as usize];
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
        scores
    }

    fn build_hit(&self, log: &MirrorLog, doc_id: u32, score: f64, query_terms: &[String]) -> Option<SearchHit> {
        let doc = self.docs[doc_id as usize];
        let session_id = &self.session_names[doc.session_idx as usize];
        let event = log.event(session_id, doc.seq)?;
        if event
            .meta
            .get("document_id")
            .and_then(Value::as_str)
            .is_some_and(|id| self.tombstoned_docs.contains(id))
        {
            return None;
        }
        Some(SearchHit {
            session_id: session_id.clone(),
            seq: event.seq,
            ts_ms: event.ts_ms,
            role: event.role.clone(),
            kind: event.kind.clone(),
            score,
            snippet: extract_snippet(&event.text, query_terms),
        })
    }
}

/// Writes `index` in the `index.bin` format that older installed binaries still read and rewrite.
fn write_legacy_index(path: &Path, index: &RefIndex) {
    fn put_u32(buf: &mut Vec<u8>, value: usize) {
        buf.extend_from_slice(&u32::try_from(value).unwrap().to_le_bytes());
    }
    fn put_str(buf: &mut Vec<u8>, text: &str) {
        put_u32(buf, text.len());
        buf.extend_from_slice(text.as_bytes());
    }
    let mut buf = b"MLOGIDX1".to_vec();
    put_u32(&mut buf, index.session_names.len());
    for (name, watermark) in index.session_names.iter().zip(&index.watermarks) {
        put_str(&mut buf, name);
        buf.extend_from_slice(&watermark.to_le_bytes());
        let summary = &index.sessions[name];
        buf.extend_from_slice(&summary.started_ms.to_le_bytes());
        buf.extend_from_slice(&summary.ended_ms.to_le_bytes());
        buf.extend_from_slice(&summary.event_count.to_le_bytes());
    }
    buf.extend_from_slice(&index.total_tokens.to_le_bytes());
    put_u32(&mut buf, index.docs.len());
    for doc in &index.docs {
        buf.extend_from_slice(&doc.session_idx.to_le_bytes());
        buf.extend_from_slice(&doc.seq.to_le_bytes());
        buf.extend_from_slice(&doc.token_count.to_le_bytes());
    }
    put_u32(&mut buf, index.tombstoned_docs.len());
    for doc_id in &index.tombstoned_docs {
        put_str(&mut buf, doc_id);
    }
    put_u32(&mut buf, index.postings.len());
    for (term, list) in &index.postings {
        put_str(&mut buf, term);
        put_u32(&mut buf, list.len());
        for posting in list {
            buf.extend_from_slice(&posting.doc_id.to_le_bytes());
            buf.extend_from_slice(&posting.term_freq.to_le_bytes());
        }
    }
    fs::write(path, buf).unwrap();
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.extend(ch.to_lowercase());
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

/// Mirrors one `MemoryStore` handle: the live index plus whether it has been loaded.
struct RefHandle {
    live: RefIndex,
    indexed: bool,
}

impl RefHandle {
    fn lazy() -> Self {
        Self {
            live: RefIndex::default(),
            indexed: false,
        }
    }

    /// `saved` plays the role of the on-disk snapshot shared by every handle.
    fn ensure_indexed(&mut self, log: &MirrorLog, saved: &mut Option<RefIndex>) {
        if self.indexed {
            return;
        }
        self.live = saved.clone().unwrap_or_default();
        let mut dirty = saved.is_none();
        for (session_id, events) in &log.sessions {
            let done = usize::try_from(self.live.watermark(session_id)).unwrap();
            if events.len() <= done {
                continue;
            }
            for event in &events[done..] {
                self.live.index_event(session_id, event);
            }
            dirty = true;
        }
        if dirty {
            *saved = Some(self.live.clone());
        }
        self.indexed = true;
    }
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x5DEE_CE66_D1CE_4E5B)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

const VOCAB: &[&str] = &[
    "lisbon",
    "alfama",
    "rust",
    "index",
    "memory",
    "worker",
    "session",
    "Tram",
    "café",
    "naïve",
    "日本",
    "ÜBER",
    "snapshot",
    "delta",
    "postings",
    "bm25",
    "x",
    "a1",
    "under_score",
    "zeta",
    "omega",
    "kernel",
    "page",
    "cache",
];

fn random_text(rng: &mut Rng) -> String {
    let words = rng.below(14);
    let mut text = String::new();
    for _ in 0..words {
        let word = if rng.chance(8) {
            format!("w{}", rng.below(400))
        } else {
            VOCAB[rng.below(VOCAB.len())].to_string()
        };
        text.push_str(&word);
        text.push_str([" ", ", ", ". ", "-", "\n"][rng.below(5)]);
    }
    text
}

fn random_event(rng: &mut Rng, ts_ms: i64) -> NewEvent {
    let mut meta = Map::new();
    let kind = if rng.chance(10) {
        "tombstone"
    } else {
        ["message", "note", "tool"][rng.below(3)]
    };
    if rng.chance(35) {
        meta.insert("document_id".into(), Value::String(format!("doc-{}", rng.below(12))));
    }
    NewEvent {
        ts_ms,
        role: ["user", "assistant", "tool"][rng.below(3)].to_string(),
        kind: kind.to_string(),
        text: random_text(rng),
        meta,
    }
}

fn random_query(rng: &mut Rng) -> String {
    let terms = 1 + rng.below(3);
    (0..terms)
        .map(|_| {
            if rng.chance(10) {
                "nowhere".to_string()
            } else if rng.chance(10) {
                format!("w{}", rng.below(400))
            } else {
                VOCAB[rng.below(VOCAB.len())].to_uppercase()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const SESSIONS: &[&str] = &["s-a", "s-b", "s-c", "s-d", "s-e"];

fn assert_hits_eq(seed: u64, op: usize, actual: &[SearchHit], expected: &[SearchHit]) {
    let key = |hits: &[SearchHit]| -> Vec<(String, u64, u64, String)> {
        hits.iter()
            .map(|hit| {
                (
                    hit.session_id.clone(),
                    hit.seq,
                    hit.score.to_bits(),
                    hit.snippet.clone(),
                )
            })
            .collect()
    };
    assert_eq!(key(actual), key(expected), "search diverged at seed {seed} op {op}");
}

struct Harness<'a> {
    root: &'a Path,
    log: MirrorLog,
    saved: Option<RefIndex>,
    stores: Vec<MemoryStore>,
    refs: Vec<RefHandle>,
    ts: i64,
}

impl Harness<'_> {
    fn reopen(&mut self, slot: usize, eager: bool) {
        self.stores[slot] = MemoryStore::open_lazy(self.root).unwrap();
        self.refs[slot] = RefHandle::lazy();
        if eager {
            self.ensure(slot);
        }
    }

    fn ensure(&mut self, slot: usize) {
        self.stores[slot].ensure_indexed().unwrap();
        self.refs[slot].ensure_indexed(&self.log, &mut self.saved);
    }

    fn append(&mut self, rng: &mut Rng, slot: usize) {
        let session = SESSIONS[rng.below(SESSIONS.len())];
        let count = if rng.chance(20) { 1 + rng.below(6) } else { 1 };
        let events: Vec<NewEvent> = (0..count)
            .map(|_| {
                self.ts += 1 + rng.below(50) as i64;
                random_event(rng, self.ts)
            })
            .collect();
        let stored = if count == 1 {
            vec![
                self.stores[slot]
                    .append(session, events.into_iter().next().unwrap())
                    .unwrap(),
            ]
        } else {
            self.stores[slot].append_batch(session, events).unwrap()
        };
        self.log.push(session, &stored);
        let handle = &mut self.refs[slot];
        if handle.indexed {
            for event in &stored {
                handle.live.index_event(session, event);
            }
        }
    }

    fn append_external(&mut self, rng: &mut Rng) {
        let session = SESSIONS[rng.below(SESSIONS.len())];
        self.ts += 1;
        let event = random_event(rng, self.ts);
        let stored = BulkWriter::open(self.root)
            .unwrap()
            .append_batch(session, vec![event])
            .unwrap();
        self.log.push(session, &stored);
    }

    /// An older binary saving its in-heap index: it rewrites `index.bin` and knows nothing of newer files.
    fn legacy_save(&mut self, slot: usize) {
        if !self.refs[slot].indexed {
            return;
        }
        write_legacy_index(&self.root.join("index.bin"), &self.refs[slot].live);
        let _ = fs::remove_file(self.root.join("index.v2"));
        self.saved = Some(self.refs[slot].live.clone());
    }

    fn check_search(&self, rng: &mut Rng, seed: u64, op: usize, slot: usize) {
        let query = random_query(rng);
        let scope = if rng.chance(30) {
            Some(if rng.chance(10) {
                "s-missing"
            } else {
                SESSIONS[rng.below(SESSIONS.len())]
            })
        } else {
            None
        };
        let limit = rng.below(12);
        let actual = self.stores[slot].sessions_search(&query, scope, limit);
        let expected = self.refs[slot].live.search(&self.log, &query, scope, limit);
        assert_hits_eq(seed, op, &actual, &expected);
    }

    fn check_sessions(&self, seed: u64, op: usize, slot: usize) {
        assert_eq!(
            self.stores[slot].sessions_list(None, None),
            self.refs[slot].live.list_sessions(),
            "sessions_list diverged at seed {seed} op {op}"
        );
    }
}

const SEEDS: u64 = 64;
const OPS_PER_SEED: usize = 200;

#[test]
fn search_matches_reference_index() {
    let mut total_ops = 0;
    let mut total_searches = 0;
    for seed in 0..SEEDS {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let mut rng = Rng::new(seed);
        let mut harness = Harness {
            root,
            log: MirrorLog::default(),
            saved: None,
            stores: vec![
                MemoryStore::open_lazy(root).unwrap(),
                MemoryStore::open_lazy(root).unwrap(),
            ],
            refs: vec![RefHandle::lazy(), RefHandle::lazy()],
            ts: 1_000,
        };
        harness.ensure(0);

        for op in 0..OPS_PER_SEED {
            let slot = usize::from(rng.chance(25));
            match rng.below(100) {
                0..=44 => harness.append(&mut rng, slot),
                45..=74 => {
                    harness.check_search(&mut rng, seed, op, slot);
                    total_searches += 1;
                }
                75..=81 => {
                    harness.stores[slot].save_index().unwrap();
                    harness.saved = Some(harness.refs[slot].live.clone());
                }
                82..=87 => {
                    let eager = rng.chance(60);
                    harness.reopen(slot, eager);
                }
                88..=90 => harness.ensure(slot),
                91..=92 => harness.legacy_save(slot),
                93..=96 => harness.append_external(&mut rng),
                _ => harness.check_sessions(seed, op, slot),
            }
            total_ops += 1;
        }
        harness.ensure(0);
        harness.check_sessions(seed, OPS_PER_SEED, 0);
        for op in 0..20 {
            harness.check_search(&mut rng, seed, OPS_PER_SEED + op, 0);
        }
    }
    assert!(total_ops >= 10_000, "ran {total_ops} operations");
    assert!(total_searches > 2_000, "ran {total_searches} searches");
}
