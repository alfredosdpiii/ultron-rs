use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::index::{Directory, IndexedDoc, Posting};
use crate::types::{Result, SessionSummary};

const MAGIC: &[u8; 8] = b"MLOGIDX2";
const LEGACY_MAGIC: &[u8; 8] = b"MLOGIDX1";
const DOC_LEN: u64 = 16;
const POSTING_LEN: u64 = 6;
const DICT_ENTRY_LEN: u64 = 24;
const FOOTER_WORDS: usize = 10;
const FOOTER_LEN: u64 = 8 * (FOOTER_WORDS as u64 + 2);
const SESSION_MIN_LEN: u64 = 36;
const STR_MIN_LEN: u64 = 4;
const CHUNK: usize = 1 << 20;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Read-only `index.v2`: postings stay on disk and are fetched per query with positioned reads.
pub(crate) struct Snapshot {
    file: File,
    layout: Layout,
}

/// File layout, all sections contiguous in this order: sessions, docs, tombstones, postings, term bytes, dictionary,
/// then the footer.
#[derive(Clone, Copy)]
struct Layout {
    session_count: u64,
    sessions_len: u64,
    doc_count: u64,
    tombstone_count: u64,
    tombstones_len: u64,
    postings_count: u64,
    blob_len: u64,
    term_count: u64,
    total_tokens: u64,
    body_hash: u64,
}

struct DictEntry {
    term_off: u64,
    term_len: u32,
    count: u32,
    post_off: u64,
}

impl Layout {
    fn head_len(&self) -> Option<u64> {
        self.sessions_len
            .checked_add(self.doc_count.checked_mul(DOC_LEN)?)?
            .checked_add(self.tombstones_len)
    }

    fn postings_off(&self) -> u64 {
        self.head_len().unwrap_or(0)
    }

    fn blob_off(&self) -> u64 {
        self.postings_off() + self.postings_count * POSTING_LEN
    }

    fn dict_off(&self) -> u64 {
        self.blob_off() + self.blob_len
    }

    fn body_len(&self) -> Option<u64> {
        self.head_len()?
            .checked_add(self.postings_count.checked_mul(POSTING_LEN)?)?
            .checked_add(self.blob_len)?
            .checked_add(self.term_count.checked_mul(DICT_ENTRY_LEN)?)
    }

    fn words(&self) -> [u64; FOOTER_WORDS] {
        [
            self.session_count,
            self.sessions_len,
            self.doc_count,
            self.tombstone_count,
            self.tombstones_len,
            self.postings_count,
            self.blob_len,
            self.term_count,
            self.total_tokens,
            self.body_hash,
        ]
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(FOOTER_LEN as usize);
        let mut sum = Checksum::default();
        for word in self.words() {
            out.extend_from_slice(&word.to_le_bytes());
        }
        sum.update(&out);
        out.extend_from_slice(&sum.finish().to_le_bytes());
        out.extend_from_slice(MAGIC);
        out
    }

    fn decode(raw: &[u8]) -> Option<Self> {
        let (fields, tail) = raw.split_at_checked(FOOTER_WORDS * 8)?;
        let (hash, magic) = tail.split_at_checked(8)?;
        if magic != MAGIC {
            return None;
        }
        let mut sum = Checksum::default();
        sum.update(fields);
        if sum.finish().to_le_bytes() != hash {
            return None;
        }
        let mut words = [0u64; FOOTER_WORDS];
        for (word, bytes) in words.iter_mut().zip(fields.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        let [
            session_count,
            sessions_len,
            doc_count,
            tombstone_count,
            tombstones_len,
            postings_count,
            blob_len,
            term_count,
            total_tokens,
            body_hash,
        ] = words;
        Some(Self {
            session_count,
            sessions_len,
            doc_count,
            tombstone_count,
            tombstones_len,
            postings_count,
            blob_len,
            term_count,
            total_tokens,
            body_hash,
        })
    }
}

impl Snapshot {
    /// Opens and fully verifies `path`; any missing, truncated or corrupt file yields `None` so the caller rebuilds.
    pub(crate) fn open(path: &Path, summaries: &HashMap<String, String>) -> Option<(Directory, Self)> {
        let file = File::open(path).ok()?;
        let file_len = file.metadata().ok()?.len();
        let body_len = file_len.checked_sub(FOOTER_LEN)?;
        let mut footer = [0u8; FOOTER_LEN as usize];
        file.read_exact_at(&mut footer, body_len).ok()?;
        let layout = Layout::decode(&footer)?;
        if layout.body_len()? != body_len
            || layout.session_count > layout.sessions_len / SESSION_MIN_LEN
            || layout.tombstone_count > layout.tombstones_len / STR_MIN_LEN
        {
            return None;
        }

        let mut body = Section::new(&file, 0, body_len);
        let mut sum = Checksum::default();
        let mut head = vec![0u8; usize::try_from(layout.head_len()?).ok()?];
        body.read_exact(&mut head).ok()?;
        sum.update(&head);
        let mut chunk = vec![0u8; CHUNK];
        loop {
            let read = body.read(&mut chunk).ok()?;
            if read == 0 {
                break;
            }
            sum.update(&chunk[..read]);
        }
        if sum.finish() != layout.body_hash {
            return None;
        }

        let dir = parse_head(&head, &layout, summaries)?;
        Some((dir, Self { file, layout }))
    }

    /// Postings of `term` in doc-id order; empty when the term is absent or the file cannot be read.
    pub(crate) fn postings(&self, term: &str) -> Vec<Posting> {
        self.find(term.as_bytes())
            .ok()
            .flatten()
            .and_then(|entry| self.read_postings(&entry).ok())
            .unwrap_or_default()
    }

    fn find(&self, term: &[u8]) -> io::Result<Option<DictEntry>> {
        let (mut lo, mut hi) = (0, self.layout.term_count);
        let mut key = Vec::new();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry = self.entry(mid)?;
            key.resize(entry.term_len as usize, 0);
            let at = entry
                .term_off
                .checked_add(u64::from(entry.term_len))
                .filter(|end| *end <= self.layout.blob_len)
                .map(|_| self.layout.blob_off() + entry.term_off)
                .ok_or_else(corrupt)?;
            self.file.read_exact_at(&mut key, at)?;
            match key.as_slice().cmp(term) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return Ok(Some(entry)),
            }
        }
        Ok(None)
    }

    fn entry(&self, idx: u64) -> io::Result<DictEntry> {
        let mut raw = [0u8; DICT_ENTRY_LEN as usize];
        self.file
            .read_exact_at(&mut raw, self.layout.dict_off() + idx * DICT_ENTRY_LEN)?;
        Ok(decode_entry(&raw))
    }

    fn read_postings(&self, entry: &DictEntry) -> io::Result<Vec<Posting>> {
        let count = u64::from(entry.count);
        if entry
            .post_off
            .checked_add(count)
            .is_none_or(|end| end > self.layout.postings_count)
        {
            return Err(corrupt());
        }
        let mut raw = vec![0u8; usize::try_from(count * POSTING_LEN).map_err(|_| corrupt())?];
        self.file
            .read_exact_at(&mut raw, self.layout.postings_off() + entry.post_off * POSTING_LEN)?;
        let (records, _) = raw.as_chunks::<{ POSTING_LEN as usize }>();
        Ok(records.iter().map(decode_posting).collect())
    }

    fn cursor(&self) -> TermCursor<'_> {
        let layout = &self.layout;
        TermCursor {
            dict: BufReader::with_capacity(
                CHUNK,
                Section::new(&self.file, layout.dict_off(), layout.term_count * DICT_ENTRY_LEN),
            ),
            blob: BufReader::with_capacity(CHUNK, Section::new(&self.file, layout.blob_off(), layout.blob_len)),
            postings: BufReader::with_capacity(
                CHUNK,
                Section::new(&self.file, layout.postings_off(), layout.postings_count * POSTING_LEN),
            ),
            remaining: layout.term_count,
        }
    }
}

/// Writes the merge of `base` and `delta` to a fresh `index.v2`, streaming postings so the index is never whole in
/// the heap, and returns a handle on the file it wrote even if another process renames over `target` afterwards.
pub(crate) fn save(
    target: &Path,
    dir: &Directory,
    base: Option<&Snapshot>,
    delta: &HashMap<String, Vec<Posting>>,
) -> Result<Snapshot> {
    let mut writer = Writer::begin(target, dir)?;
    let mut fresh: Vec<(&String, &Vec<Posting>)> = delta.iter().collect();
    fresh.sort_unstable_by(|left, right| left.0.cmp(right.0));
    let mut fresh = fresh.into_iter().peekable();
    let mut stored = BaseTerms::new(base)?;

    loop {
        let next_fresh: Option<&String> = fresh.peek().map(|(term, _)| *term);
        let from_base = stored.take_through(next_fresh.map(String::as_bytes));
        let take_fresh = next_fresh.is_some_and(|next| {
            from_base
                .as_ref()
                .is_none_or(|(term, _)| term.as_slice() == next.as_bytes())
        });
        let delta_list = if take_fresh {
            fresh.next().map_or(&[][..], |(_, list)| list.as_slice())
        } else {
            &[]
        };
        let had_base = from_base.is_some();
        let (term, base_count) = match (from_base, next_fresh) {
            (Some(head), _) => head,
            (None, Some(next)) => (next.as_bytes().to_vec(), 0),
            (None, None) => break,
        };
        let total = u64::from(base_count) + delta_list.len() as u64;
        writer.begin_term(&term, u32::try_from(total).map_err(|_| corrupt())?);
        if had_base {
            stored.copy_and_advance(base_count, &mut writer)?;
        }
        for posting in delta_list {
            writer.put(&encode_posting(*posting))?;
        }
    }
    writer.finish(target)
}

/// The base snapshot's terms in byte order, with the next one held back until the merge consumes it.
struct BaseTerms<'a> {
    cursor: Option<TermCursor<'a>>,
    head: Option<(Vec<u8>, u32)>,
}

impl<'a> BaseTerms<'a> {
    fn new(base: Option<&'a Snapshot>) -> io::Result<Self> {
        let mut cursor = base.map(Snapshot::cursor);
        let head = match cursor.as_mut() {
            Some(cursor) => cursor.next_term()?,
            None => None,
        };
        Ok(Self { cursor, head })
    }

    /// Takes the held term when it sorts at or before `limit` (any term when `limit` is `None`).
    fn take_through(&mut self, limit: Option<&[u8]>) -> Option<(Vec<u8>, u32)> {
        let due = self
            .head
            .as_ref()
            .is_some_and(|(term, _)| limit.is_none_or(|limit| term.as_slice() <= limit));
        if due { self.head.take() } else { None }
    }

    fn copy_and_advance(&mut self, count: u32, out: &mut impl Write) -> io::Result<()> {
        let cursor = self.cursor.as_mut().ok_or_else(corrupt)?;
        cursor.copy_postings(count, out)?;
        self.head = cursor.next_term()?;
        Ok(())
    }
}

/// One-time conversion of the legacy `index.bin` into `index.v2`; `index.bin` is only read. `Ok(None)` when it is
/// absent or unreadable, so the caller rebuilds from the event log.
pub(crate) fn import_legacy(
    legacy: &Path,
    target: &Path,
    summaries: &HashMap<String, String>,
) -> Result<Option<(Directory, Snapshot)>> {
    let Ok(file) = File::open(legacy) else {
        return Ok(None);
    };
    let Some((dir, mut terms, blob)) = scan_legacy(&file, summaries) else {
        return Ok(None);
    };
    terms.sort_unstable_by(|left, right| left.term(&blob).cmp(right.term(&blob)));

    let mut writer = Writer::begin(target, &dir)?;
    let mut raw = Vec::new();
    for term in &terms {
        raw.resize(
            usize::try_from(u64::from(term.count) * POSTING_LEN).map_err(|_| corrupt())?,
            0,
        );
        if file.read_exact_at(&mut raw, term.post_off).is_err() {
            return Ok(None);
        }
        writer.begin_term(term.term(&blob), term.count);
        writer.put(&raw)?;
    }
    let snapshot = writer.finish(target)?;
    Ok(Some((dir, snapshot)))
}

struct LegacyTerm {
    start: usize,
    len: usize,
    post_off: u64,
    count: u32,
}

impl LegacyTerm {
    fn term<'a>(&self, blob: &'a [u8]) -> &'a [u8] {
        blob.get(self.start..self.start + self.len).unwrap_or_default()
    }
}

/// Reads the legacy header into a `Directory` and only locates each term's postings, so peak memory stays near the
/// size of the term dictionary rather than the whole index.
fn scan_legacy(file: &File, summaries: &HashMap<String, String>) -> Option<(Directory, Vec<LegacyTerm>, Vec<u8>)> {
    let file_len = file.metadata().ok()?.len();
    let mut fields = Fields::new(BufReader::with_capacity(CHUNK, file), file_len);
    if &fields.bytes::<8>()? != LEGACY_MAGIC {
        return None;
    }
    let mut dir = Directory::default();
    let session_count = u64::from(fields.u32()?);
    read_sessions(&mut fields, session_count, summaries, &mut dir)?;
    dir.total_tokens = fields.u64()?;
    let doc_count = u64::from(fields.u32()?);
    read_docs(&mut fields, doc_count, &mut dir)?;
    let tombstone_count = u64::from(fields.u32()?);
    read_tombstones(&mut fields, tombstone_count, &mut dir)?;

    let term_count = u64::from(fields.u32()?);
    let mut terms = Vec::with_capacity(capacity(term_count, fields.left, 8));
    let mut blob = Vec::new();
    for _ in 0..term_count {
        let len = u64::from(fields.u32()?);
        if len > fields.left {
            return None;
        }
        let start = blob.len();
        blob.resize(start + usize::try_from(len).ok()?, 0);
        fields.inner.read_exact(&mut blob[start..]).ok()?;
        fields.left -= len;
        let count = fields.u32()?;
        let post_off = file_len - fields.left;
        let skip = u64::from(count) * POSTING_LEN;
        if skip > fields.left {
            return None;
        }
        fields.inner.seek_relative(i64::try_from(skip).ok()?).ok()?;
        fields.left -= skip;
        terms.push(LegacyTerm {
            start,
            len: blob.len() - start,
            post_off,
            count,
        });
    }
    Some((dir, terms, blob))
}

fn parse_head(head: &[u8], layout: &Layout, summaries: &HashMap<String, String>) -> Option<Directory> {
    let mut dir = Directory {
        total_tokens: layout.total_tokens,
        ..Directory::default()
    };
    let (sessions, rest) = head.split_at_checked(usize::try_from(layout.sessions_len).ok()?)?;
    let (docs, tombstones) = rest.split_at_checked(usize::try_from(layout.doc_count * DOC_LEN).ok()?)?;

    let mut fields = Fields::new(sessions, layout.sessions_len);
    read_sessions(&mut fields, layout.session_count, summaries, &mut dir)?;
    let mut fields_docs = Fields::new(docs, layout.doc_count * DOC_LEN);
    read_docs(&mut fields_docs, layout.doc_count, &mut dir)?;
    let mut fields_tomb = Fields::new(tombstones, layout.tombstones_len);
    read_tombstones(&mut fields_tomb, layout.tombstone_count, &mut dir)?;
    (fields.left == 0 && fields_tomb.left == 0).then_some(dir)
}

fn read_sessions<R: Read>(
    fields: &mut Fields<R>,
    count: u64,
    summaries: &HashMap<String, String>,
    dir: &mut Directory,
) -> Option<()> {
    let cap = capacity(count, fields.left, SESSION_MIN_LEN);
    dir.session_names.reserve(cap);
    dir.watermarks.reserve(cap);
    for _ in 0..count {
        let name = fields.str()?;
        let watermark = fields.u64()?;
        let started_ms = fields.i64()?;
        let ended_ms = fields.i64()?;
        let event_count = fields.u64()?;
        let idx = u32::try_from(dir.session_names.len()).ok()?;
        dir.sessions.insert(
            name.clone(),
            SessionSummary {
                session_id: name.clone(),
                started_ms,
                ended_ms,
                event_count,
                summary: summaries.get(&name).cloned(),
            },
        );
        dir.session_ids.insert(name.clone(), idx);
        dir.session_names.push(name);
        dir.watermarks.push(watermark);
    }
    Some(())
}

fn read_docs<R: Read>(fields: &mut Fields<R>, count: u64, dir: &mut Directory) -> Option<()> {
    dir.docs.reserve(capacity(count, fields.left, DOC_LEN));
    for _ in 0..count {
        dir.docs.push(IndexedDoc {
            session_idx: fields.u32()?,
            seq: fields.u64()?,
            token_count: fields.u32()?,
        });
    }
    Some(())
}

fn read_tombstones<R: Read>(fields: &mut Fields<R>, count: u64, dir: &mut Directory) -> Option<()> {
    dir.tombstoned_docs.reserve(capacity(count, fields.left, STR_MIN_LEN));
    for _ in 0..count {
        dir.tombstoned_docs.insert(fields.str()?);
    }
    Some(())
}

/// Bounds a preallocation by what the remaining bytes could hold, so a corrupt count cannot request a huge buffer.
fn capacity(count: u64, left: u64, record_len: u64) -> usize {
    usize::try_from(count.min(left / record_len)).unwrap_or(0)
}

/// Streams a new snapshot to a unique temp file next to `target`; the temp file is removed unless `finish` renames it.
struct Writer {
    out: Hashing,
    temp: PathBuf,
    renamed: bool,
    layout: Layout,
    written: u64,
    blob: Vec<u8>,
    dict: Vec<u8>,
}

impl Writer {
    fn begin(target: &Path, dir: &Directory) -> Result<Self> {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = target.file_name().and_then(|name| name.to_str()).unwrap_or("index");
        let temp = target.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&temp)?;
        let mut writer = Self {
            out: Hashing {
                file,
                sum: Checksum::default(),
                pending: Vec::with_capacity(CHUNK),
            },
            temp,
            renamed: false,
            layout: Layout {
                session_count: dir.session_names.len() as u64,
                sessions_len: 0,
                doc_count: dir.docs.len() as u64,
                tombstone_count: dir.tombstoned_docs.len() as u64,
                tombstones_len: 0,
                postings_count: 0,
                blob_len: 0,
                term_count: 0,
                total_tokens: dir.total_tokens,
                body_hash: 0,
            },
            written: 0,
            blob: Vec::new(),
            dict: Vec::new(),
        };
        writer.write_head(dir)?;
        Ok(writer)
    }

    fn write_head(&mut self, dir: &Directory) -> io::Result<()> {
        for (idx, name) in dir.session_names.iter().enumerate() {
            self.put_str(name)?;
            let summary = dir.sessions.get(name);
            self.put(&dir.watermarks.get(idx).copied().unwrap_or(0).to_le_bytes())?;
            self.put(&summary.map_or(0, |item| item.started_ms).to_le_bytes())?;
            self.put(&summary.map_or(0, |item| item.ended_ms).to_le_bytes())?;
            self.put(&summary.map_or(0, |item| item.event_count).to_le_bytes())?;
        }
        self.layout.sessions_len = self.written;
        for doc in &dir.docs {
            self.put(&doc.session_idx.to_le_bytes())?;
            self.put(&doc.seq.to_le_bytes())?;
            self.put(&doc.token_count.to_le_bytes())?;
        }
        let before = self.written;
        for doc_id in &dir.tombstoned_docs {
            self.put_str(doc_id)?;
        }
        self.layout.tombstones_len = self.written - before;
        Ok(())
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.written += bytes.len() as u64;
        self.out.write_all(bytes)
    }

    fn put_str(&mut self, text: &str) -> io::Result<()> {
        let len = u32::try_from(text.len()).map_err(|_| corrupt())?;
        self.put(&len.to_le_bytes())?;
        self.put(text.as_bytes())
    }

    /// Registers the next term in byte order; the caller then writes exactly `count` postings.
    fn begin_term(&mut self, term: &[u8], count: u32) {
        self.dict.extend_from_slice(&(self.blob.len() as u64).to_le_bytes());
        self.dict
            .extend_from_slice(&u32::try_from(term.len()).unwrap_or(u32::MAX).to_le_bytes());
        self.dict.extend_from_slice(&count.to_le_bytes());
        self.dict.extend_from_slice(&self.layout.postings_count.to_le_bytes());
        self.blob.extend_from_slice(term);
        self.layout.postings_count += u64::from(count);
        self.layout.term_count += 1;
    }

    fn finish(mut self, target: &Path) -> Result<Snapshot> {
        let blob = std::mem::take(&mut self.blob);
        let dict = std::mem::take(&mut self.dict);
        self.put(&blob)?;
        self.put(&dict)?;
        self.out.flush()?;
        let hashing = &self.out;
        let mut layout = self.layout;
        layout.blob_len = blob.len() as u64;
        layout.body_hash = hashing.sum.clone().finish();
        if layout.body_len() != Some(self.written) {
            return Err(corrupt().into());
        }
        hashing.file.write_all_at(&layout.encode(), self.written)?;
        let file = hashing.file.try_clone()?;
        std::fs::rename(&self.temp, target)?;
        self.renamed = true;
        Ok(Snapshot { file, layout })
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.put(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.renamed {
            // Best effort: a temp file left behind is an unreferenced dotfile, never read as an index.
            std::fs::remove_file(&self.temp).ok();
        }
    }
}

/// Buffers writes in `CHUNK`s and checksums every byte; unflushed bytes only matter to `finish`, which flushes.
struct Hashing {
    file: File,
    sum: Checksum,
    pending: Vec<u8>,
}

impl Write for Hashing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.sum.update(buf);
        self.pending.extend_from_slice(buf);
        if self.pending.len() >= CHUNK {
            self.flush()?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.write_all(&self.pending)?;
        self.pending.clear();
        Ok(())
    }
}

struct TermCursor<'a> {
    dict: BufReader<Section<'a>>,
    blob: BufReader<Section<'a>>,
    postings: BufReader<Section<'a>>,
    remaining: u64,
}

impl TermCursor<'_> {
    fn next_term(&mut self) -> io::Result<Option<(Vec<u8>, u32)>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        let mut raw = [0u8; DICT_ENTRY_LEN as usize];
        self.dict.read_exact(&mut raw)?;
        let entry = decode_entry(&raw);
        let mut term = vec![0u8; entry.term_len as usize];
        self.blob.read_exact(&mut term)?;
        Ok(Some((term, entry.count)))
    }

    fn copy_postings(&mut self, count: u32, out: &mut impl Write) -> io::Result<()> {
        let len = u64::from(count) * POSTING_LEN;
        if io::copy(&mut (&mut self.postings).take(len), out)? != len {
            return Err(corrupt());
        }
        Ok(())
    }
}

/// A byte range of a file read with positioned reads, so it never moves a shared file offset.
struct Section<'a> {
    file: &'a File,
    pos: u64,
    end: u64,
}

impl<'a> Section<'a> {
    fn new(file: &'a File, start: u64, len: u64) -> Self {
        Self {
            file,
            pos: start,
            end: start.saturating_add(len),
        }
    }
}

impl Read for Section<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let want = usize::try_from(self.end - self.pos)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        if want == 0 {
            return Ok(0);
        }
        let read = self.file.read_at(&mut buf[..want], self.pos)?;
        self.pos += read as u64;
        Ok(read)
    }
}

struct Fields<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Fields<R> {
    fn new(inner: R, left: u64) -> Self {
        Self { inner, left }
    }

    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.left = self.left.checked_sub(N as u64)?;
        let mut raw = [0u8; N];
        self.inner.read_exact(&mut raw).ok()?;
        Some(raw)
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes().map(u64::from_le_bytes)
    }

    fn i64(&mut self) -> Option<i64> {
        self.bytes().map(i64::from_le_bytes)
    }

    fn str(&mut self) -> Option<String> {
        let len = u64::from(self.u32()?);
        self.left = self.left.checked_sub(len)?;
        let mut raw = vec![0u8; usize::try_from(len).ok()?];
        self.inner.read_exact(&mut raw).ok()?;
        String::from_utf8(raw).ok()
    }
}

/// Word-at-a-time checksum: each step is a bijection of the state for a fixed word, so any single changed word, and
/// with it any single flipped bit, changes the result.
#[derive(Clone, Default)]
struct Checksum {
    state: u64,
    tail: [u8; 8],
    tail_len: usize,
    total: u64,
}

impl Checksum {
    fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        if self.tail_len > 0 {
            let take = (8 - self.tail_len).min(data.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&data[..take]);
            self.tail_len += take;
            data = &data[take..];
            if self.tail_len < 8 {
                return;
            }
            self.word(u64::from_le_bytes(self.tail));
            self.tail_len = 0;
        }
        let (words, rest) = data.as_chunks::<8>();
        for word in words {
            self.word(u64::from_le_bytes(*word));
        }
        self.tail[..rest.len()].copy_from_slice(rest);
        self.tail_len = rest.len();
    }

    fn word(&mut self, word: u64) {
        self.state = (self.state ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
    }

    fn finish(mut self) -> u64 {
        let mut last = [0u8; 8];
        last[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
        self.word(u64::from_le_bytes(last));
        self.word(self.total);
        self.state
    }
}

fn decode_entry(raw: &[u8; DICT_ENTRY_LEN as usize]) -> DictEntry {
    let word = |at: usize| {
        let mut out = [0u8; 8];
        out.copy_from_slice(&raw[at..at + 8]);
        u64::from_le_bytes(out)
    };
    let half = |at: usize| {
        let mut out = [0u8; 4];
        out.copy_from_slice(&raw[at..at + 4]);
        u32::from_le_bytes(out)
    };
    DictEntry {
        term_off: word(0),
        term_len: half(8),
        count: half(12),
        post_off: word(16),
    }
}

fn decode_posting(raw: &[u8; POSTING_LEN as usize]) -> Posting {
    Posting {
        doc_id: u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        term_freq: u16::from_le_bytes([raw[4], raw[5]]),
    }
}

fn encode_posting(posting: Posting) -> [u8; POSTING_LEN as usize] {
    let mut out = [0u8; POSTING_LEN as usize];
    out[..4].copy_from_slice(&posting.doc_id.to_le_bytes());
    out[4..].copy_from_slice(&posting.term_freq.to_le_bytes());
    out
}

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "memory-log index.v2 is inconsistent")
}
