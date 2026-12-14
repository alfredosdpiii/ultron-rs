//! Binary codec and atomic persistence for the Tier 1 (`MetaIndex`) and Tier 2 (`DetailsIndex`) session caches.
//!
//! Layout: `[8-byte magic][u32 version][i128 saved_at_ns][payload...][u64 checksum_64]`.
//! Each directory in `MetaIndex` stores its distinct `cwds` and a length-prefixed `files_blob` so cold directories
//! are skipped in O(1) with zero per-file decoding or heap allocations. Every decoded length is bounded by
//! remaining input bytes so truncated or corrupt files cleanly return `None`.

use crate::index::{
    CachedDetailsEntry, CachedDir, CachedFile, CachedHeader, CachedSummary, DetailsIndex, DirFiles, DirFingerprint,
    FileFingerprint, MetaIndex,
};
use std::io::Write;
use std::path::Path;

const META_MAGIC: &[u8; 8] = b"ULTSIDX2";
const DETAILS_MAGIC: &[u8; 8] = b"ULTDIDX2";
const FORMAT_VERSION: u32 = 2;

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x100000001b3;

fn checksum_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET;
    let (chunks, remainder) = bytes.as_chunks::<8>();
    for chunk in chunks {
        hash = (hash ^ u64::from_le_bytes(*chunk)).wrapping_mul(FNV_PRIME);
    }
    for &b in remainder {
        hash = (hash ^ u64::from(b)).wrapping_mul(FNV_PRIME);
    }
    hash
}

struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn new(magic: &[u8; 8], saved_at_ns: i128) -> Self {
        let mut buf = Vec::with_capacity(4096);
        buf.extend_from_slice(magic);
        buf.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&saved_at_ns.to_le_bytes());
        Self { buf }
    }

    fn raw_empty(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
        }
    }

    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn i64(&mut self, v: i64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn i128(&mut self, v: i128) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    fn str(&mut self, s: &str) {
        self.u32(u32::try_from(s.len()).unwrap_or(u32::MAX));
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn opt_str(&mut self, s: Option<&str>) {
        match s {
            Some(v) => {
                self.u8(1);
                self.str(v);
            }
            None => self.u8(0),
        }
    }

    fn bytes(&mut self, data: &[u8]) {
        self.u32(u32::try_from(data.len()).unwrap_or(u32::MAX));
        self.buf.extend_from_slice(data);
    }

    fn file_fp(&mut self, fp: FileFingerprint) {
        self.i128(fp.mtime_ns);
        self.u64(fp.size_bytes);
        self.u64(fp.ino);
    }

    fn dir_fp(&mut self, fp: DirFingerprint) {
        self.i128(fp.mtime_ns);
        self.i128(fp.ctime_ns);
        self.u64(fp.ino);
    }

    fn finish(mut self) -> Vec<u8> {
        let sum = checksum_64(&self.buf);
        self.u64(sum);
        self.buf
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn open(raw: &'a [u8], expected_magic: &[u8; 8]) -> Option<(Self, i128)> {
        if raw.len() < 8 + 4 + 16 + 8 {
            return None;
        }
        let body_len = raw.len() - 8;
        let expected_sum = u64::from_le_bytes(raw[body_len..].try_into().ok()?);
        if checksum_64(&raw[..body_len]) != expected_sum {
            return None;
        }
        let mut r = Self {
            data: &raw[..body_len],
            pos: 0,
        };
        if r.take(8)? != expected_magic || r.u32()? != FORMAT_VERSION {
            return None;
        }
        let saved_at_ns = r.i128()?;
        Some((r, saved_at_ns))
    }

    fn from_slice(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.remaining() {
            return None;
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Some(slice)
    }

    fn skip_span(&mut self) -> Option<(usize, usize)> {
        let len = self.u32()? as usize;
        if len > self.remaining() {
            return None;
        }
        let start = self.pos;
        self.pos += len;
        Some((start, len))
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn bool_u8(&mut self) -> Option<bool> {
        match self.u8()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i128(&mut self) -> Option<i128> {
        Some(i128::from_le_bytes(self.take(16)?.try_into().ok()?))
    }

    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(self.u64()?))
    }

    fn str(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        std::str::from_utf8(self.take(len)?).ok().map(str::to_string)
    }

    fn opt_str(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.str()?)),
            _ => None,
        }
    }

    fn file_fp(&mut self) -> Option<FileFingerprint> {
        Some(FileFingerprint {
            mtime_ns: self.i128()?,
            size_bytes: self.u64()?,
            ino: self.u64()?,
        })
    }

    fn dir_fp(&mut self) -> Option<DirFingerprint> {
        Some(DirFingerprint {
            mtime_ns: self.i128()?,
            ctime_ns: self.i128()?,
            ino: self.u64()?,
        })
    }

    fn bounded_count(&mut self) -> Option<usize> {
        let count = self.u32()? as usize;
        (count <= self.remaining()).then_some(count)
    }

    fn at_end(&self) -> bool {
        self.pos == self.data.len()
    }
}

fn write_cached_file(w: &mut Writer, f: &CachedFile) {
    w.str(&f.file_name);
    w.file_fp(f.fp);
    w.f64(f.modified_at_ms);
    match &f.header {
        None => w.u8(0),
        Some(h) => {
            w.u8(1);
            w.str(&h.id);
            w.i64(h.created_at);
            w.i64(h.storage_version);
            w.str(&h.cwd);
            w.opt_str(h.parent_session_id.as_deref());
            w.opt_str(h.legacy_parent_session_path.as_deref());
        }
    }
    match &f.summary {
        None => w.u8(0),
        Some(s) => {
            w.u8(1);
            w.opt_str(s.name.as_deref());
            w.u8(u8::from(s.automatic_name));
            w.str(&s.first_message);
        }
    }
}

fn read_cached_header(r: &mut Reader<'_>) -> Option<Option<CachedHeader>> {
    match r.u8()? {
        0 => Some(None),
        1 => Some(Some(CachedHeader {
            id: r.str()?,
            created_at: r.i64()?,
            storage_version: r.i64()?,
            cwd: r.str()?,
            parent_session_id: r.opt_str()?,
            legacy_parent_session_path: r.opt_str()?,
        })),
        _ => None,
    }
}

fn read_cached_summary(r: &mut Reader<'_>) -> Option<Option<CachedSummary>> {
    match r.u8()? {
        0 => Some(None),
        1 => Some(Some(CachedSummary {
            name: r.opt_str()?,
            automatic_name: r.bool_u8()?,
            first_message: r.str()?,
        })),
        _ => None,
    }
}

fn read_cached_file(r: &mut Reader<'_>) -> Option<CachedFile> {
    Some(CachedFile {
        file_name: r.str()?,
        fp: r.file_fp()?,
        modified_at_ms: r.f64()?,
        header: read_cached_header(r)?,
        summary: read_cached_summary(r)?,
    })
}

fn encode_dir_files_blob(files: &[CachedFile]) -> Vec<u8> {
    let mut w = Writer::raw_empty(files.len().saturating_mul(128) + 4);
    w.u32(u32::try_from(files.len()).unwrap_or(u32::MAX));
    for file in files {
        write_cached_file(&mut w, file);
    }
    w.buf
}

pub(crate) fn decode_dir_files(blob: &[u8]) -> Option<Vec<CachedFile>> {
    let mut r = Reader::from_slice(blob);
    let count = r.bounded_count()?;
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        files.push(read_cached_file(&mut r)?);
    }
    r.at_end().then_some(files)
}

fn read_cached_dir(r: &mut Reader<'_>) -> Option<CachedDir> {
    let dir_name = r.str()?;
    let fp = r.dir_fp()?;
    let has_empty_negative = r.bool_u8()?;
    let cwd_count = r.bounded_count()?;
    let mut cwds = Vec::with_capacity(cwd_count);
    for _ in 0..cwd_count {
        cwds.push(r.str()?);
    }
    let (start, len) = r.skip_span()?;
    Some(CachedDir {
        dir_name,
        fp,
        has_empty_negative,
        cwds,
        files: DirFiles::Raw { start, len },
    })
}

pub(crate) fn encode_meta(index: &MetaIndex) -> Vec<u8> {
    let mut w = Writer::new(META_MAGIC, index.saved_at_ns);
    w.str(&index.root_path);
    w.u32(u32::try_from(index.dirs.len()).unwrap_or(u32::MAX));
    for dir in &index.dirs {
        w.str(&dir.dir_name);
        w.dir_fp(dir.fp);
        w.u8(u8::from(dir.has_empty_negative));
        w.u32(u32::try_from(dir.cwds.len()).unwrap_or(u32::MAX));
        for cwd in &dir.cwds {
            w.str(cwd);
        }
        match &dir.files {
            DirFiles::Decoded(files) => {
                let blob = encode_dir_files_blob(files);
                w.bytes(&blob);
            }
            DirFiles::Raw { start, len } => {
                let slice = index.backing.get(*start..*start + *len).unwrap_or(&[]);
                w.bytes(slice);
            }
        }
    }
    w.finish()
}

pub(crate) fn decode_meta(raw: Vec<u8>, expected_root: &str) -> Option<MetaIndex> {
    let (saved_at_ns, root_path, dirs) = {
        let (mut r, saved_at_ns) = Reader::open(&raw, META_MAGIC)?;
        let root_path = r.str()?;
        if root_path != expected_root {
            return None;
        }
        let count = r.bounded_count()?;
        let mut dirs = Vec::with_capacity(count);
        for _ in 0..count {
            dirs.push(read_cached_dir(&mut r)?);
        }
        if !r.at_end() {
            return None;
        }
        (saved_at_ns, root_path, dirs)
    };
    Some(MetaIndex {
        saved_at_ns,
        root_path,
        dirs,
        backing: raw,
    })
}

pub(crate) fn encode_details(index: &DetailsIndex) -> Vec<u8> {
    let mut w = Writer::new(DETAILS_MAGIC, index.saved_at_ns);
    w.str(&index.dir_name);
    w.u32(u32::try_from(index.entries.len()).unwrap_or(u32::MAX));
    for e in &index.entries {
        w.str(&e.file_name);
        w.file_fp(e.fp);
        w.opt_str(e.name.as_deref());
        w.u8(u8::from(e.automatic_name));
        w.str(&e.first_message);
        w.u64(e.message_count as u64);
        w.str(&e.all_messages_text);
    }
    w.finish()
}

fn read_details_entry(r: &mut Reader<'_>) -> Option<CachedDetailsEntry> {
    Some(CachedDetailsEntry {
        file_name: r.str()?,
        fp: r.file_fp()?,
        name: r.opt_str()?,
        automatic_name: r.bool_u8()?,
        first_message: r.str()?,
        message_count: usize::try_from(r.u64()?).ok()?,
        all_messages_text: r.str()?,
    })
}

pub(crate) fn decode_details(raw: &[u8], expected_dir: &str) -> Option<DetailsIndex> {
    let (mut r, saved_at_ns) = Reader::open(raw, DETAILS_MAGIC)?;
    let dir_name = r.str()?;
    if dir_name != expected_dir {
        return None;
    }
    let count = r.bounded_count()?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        entries.push(read_details_entry(&mut r)?);
    }
    r.at_end().then_some(DetailsIndex {
        saved_at_ns,
        dir_name,
        entries,
    })
}

/// Atomically write `bytes` to `target` using `jsrt::fs::TempFile` (unique sibling dotfile + POSIX rename).
/// Omits `fsync` because indexes are checksummed reconstructible caches: any torn power-loss write fails checksum
/// validation and rebuilds transparently without blocking reads on filesystem-wide journal flushes.
pub(crate) fn persist_atomic(target: &Path, bytes: &[u8]) {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty())
        && std::fs::create_dir_all(parent).is_err()
    {
        return;
    }
    let Ok(temp) = jsrt::fs::TempFile::create(target) else {
        return;
    };
    let mut file = temp.file();
    if file.write_all(bytes).is_err() {
        return;
    }
    let _ = temp.persist(target);
}
