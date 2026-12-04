use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use crate::index::{IndexedDoc, Posting};
use crate::types::{Result, SessionSummary};

const MAGIC: &[u8; 8] = b"MLOGIDX1";

pub(crate) struct PersistedIndex {
    pub(crate) session_names: Vec<String>,
    pub(crate) watermarks: Vec<u64>,
    pub(crate) sessions: HashMap<String, SessionSummary>,
    pub(crate) docs: Vec<IndexedDoc>,
    pub(crate) tombstoned_docs: HashSet<String>,
    pub(crate) postings: HashMap<String, Vec<Posting>>,
    pub(crate) total_tokens: u64,
}

pub(crate) struct IndexRef<'a> {
    pub(crate) session_names: &'a [String],
    pub(crate) watermarks: &'a [u64],
    pub(crate) sessions: &'a HashMap<String, SessionSummary>,
    pub(crate) docs: &'a [IndexedDoc],
    pub(crate) tombstoned_docs: &'a HashSet<String>,
    pub(crate) postings: &'a HashMap<String, Vec<Posting>>,
    pub(crate) total_tokens: u64,
}

pub(crate) fn save(path: &Path, snapshot: &IndexRef<'_>) -> Result<()> {
    let mut buf = Vec::with_capacity(64 * 1024);
    buf.extend_from_slice(MAGIC);

    write_u32(&mut buf, snapshot.session_names.len());
    for (idx, name) in snapshot.session_names.iter().enumerate() {
        write_str(&mut buf, name);
        let watermark = snapshot.watermarks.get(idx).copied().unwrap_or(0);
        buf.extend_from_slice(&watermark.to_le_bytes());
        let summary = snapshot.sessions.get(name);
        let started = summary.map_or(0, |item| item.started_ms);
        let ended = summary.map_or(0, |item| item.ended_ms);
        let count = summary.map_or(0, |item| item.event_count);
        buf.extend_from_slice(&started.to_le_bytes());
        buf.extend_from_slice(&ended.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
    }

    buf.extend_from_slice(&snapshot.total_tokens.to_le_bytes());

    write_u32(&mut buf, snapshot.docs.len());
    for doc in snapshot.docs {
        buf.extend_from_slice(&doc.session_idx.to_le_bytes());
        buf.extend_from_slice(&doc.seq.to_le_bytes());
        buf.extend_from_slice(&doc.token_count.to_le_bytes());
    }

    write_u32(&mut buf, snapshot.tombstoned_docs.len());
    for doc_id in snapshot.tombstoned_docs {
        write_str(&mut buf, doc_id);
    }

    write_u32(&mut buf, snapshot.postings.len());
    for (term, list) in snapshot.postings {
        write_str(&mut buf, term);
        write_u32(&mut buf, list.len());
        for posting in list {
            buf.extend_from_slice(&posting.doc_id.to_le_bytes());
            buf.extend_from_slice(&posting.term_freq.to_le_bytes());
        }
    }

    jsrt::fs::atomic_write(path, &buf)?;
    Ok(())
}

pub(crate) fn load(path: &Path, summaries: &HashMap<String, String>) -> Result<Option<PersistedIndex>> {
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(path)?;
    Ok(decode(&bytes, summaries))
}

fn decode(bytes: &[u8], custom_summaries: &HashMap<String, String>) -> Option<PersistedIndex> {
    let mut reader = SliceReader::new(bytes);
    if reader.take(MAGIC.len())? != MAGIC {
        return None;
    }

    let session_count = reader.read_u32()? as usize;
    let mut session_names = Vec::with_capacity(session_count);
    let mut watermarks = Vec::with_capacity(session_count);
    let mut sessions = HashMap::with_capacity(session_count);

    for _ in 0..session_count {
        let name = reader.read_str()?;
        let watermark = reader.read_u64()?;
        let started_ms = reader.read_i64()?;
        let ended_ms = reader.read_i64()?;
        let event_count = reader.read_u64()?;
        let summary = custom_summaries.get(&name).cloned();
        sessions.insert(
            name.clone(),
            SessionSummary {
                session_id: name.clone(),
                started_ms,
                ended_ms,
                event_count,
                summary,
            },
        );
        session_names.push(name);
        watermarks.push(watermark);
    }

    let total_tokens = reader.read_u64()?;
    let docs = decode_docs(&mut reader)?;
    let tombstoned_docs = decode_tombstones(&mut reader)?;
    let postings = decode_postings(&mut reader)?;

    Some(PersistedIndex {
        session_names,
        watermarks,
        sessions,
        docs,
        tombstoned_docs,
        postings,
        total_tokens,
    })
}

fn decode_docs(reader: &mut SliceReader<'_>) -> Option<Vec<IndexedDoc>> {
    let count = reader.read_u32()? as usize;
    let mut docs = Vec::with_capacity(count);
    for _ in 0..count {
        docs.push(IndexedDoc {
            session_idx: reader.read_u32()?,
            seq: reader.read_u64()?,
            token_count: reader.read_u32()?,
        });
    }
    Some(docs)
}

fn decode_tombstones(reader: &mut SliceReader<'_>) -> Option<HashSet<String>> {
    let count = reader.read_u32()? as usize;
    let mut set = HashSet::with_capacity(count);
    for _ in 0..count {
        set.insert(reader.read_str()?);
    }
    Some(set)
}

fn decode_postings(reader: &mut SliceReader<'_>) -> Option<HashMap<String, Vec<Posting>>> {
    let term_count = reader.read_u32()? as usize;
    let mut map = HashMap::with_capacity(term_count);
    for _ in 0..term_count {
        let term = reader.read_str()?;
        let posting_count = reader.read_u32()? as usize;
        let mut list = Vec::with_capacity(posting_count);
        for _ in 0..posting_count {
            list.push(Posting {
                doc_id: reader.read_u32()?,
                term_freq: reader.read_u16()?,
            });
        }
        map.insert(term, list);
    }
    Some(map)
}

fn write_u32(buf: &mut Vec<u8>, value: usize) {
    let clamped = u32::try_from(value).unwrap_or(u32::MAX);
    buf.extend_from_slice(&clamped.to_le_bytes());
}

fn write_str(buf: &mut Vec<u8>, text: &str) {
    write_u32(buf, text.len());
    buf.extend_from_slice(text.as_bytes());
}

struct SliceReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.data.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn read_u16(&mut self) -> Option<u16> {
        let raw: [u8; 2] = self.take(2)?.try_into().ok()?;
        Some(u16::from_le_bytes(raw))
    }

    fn read_u32(&mut self) -> Option<u32> {
        let raw: [u8; 4] = self.take(4)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let raw: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(u64::from_le_bytes(raw))
    }

    fn read_i64(&mut self) -> Option<i64> {
        let raw: [u8; 8] = self.take(8)?.try_into().ok()?;
        Some(i64::from_le_bytes(raw))
    }

    fn read_str(&mut self) -> Option<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes).ok().map(str::to_string)
    }
}
