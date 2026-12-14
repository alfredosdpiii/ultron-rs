//! Streaming byte-prefiltered scanner for format-4 and legacy v3 session JSONL files.
//!
//! Skips non-matching lines (`toolResult` bodies, run-journal progress frames, usage rows, durable lists) at raw-byte
//! speed before calling `serde_json::from_str`, while preserving exact equivalence with `names::session_details`.

use crate::catalog::metadata_from_header;
use crate::codec::{self, ParsedHeader};
use crate::legacy_v3::normalize_header;
use crate::names::{DetailsAcc, SessionDetails};
use crate::repo::Metadata;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

const READ_BUF_CAPACITY: usize = 64 * 1024;
const MAX_RETAINED_LINE_BUF: usize = 1024 * 1024;

const NEEDLE_SESSION: &[u8] = b"session";
const NEEDLE_ROLE: &[u8] = b"role";
const NEEDLE_USER: &[u8] = b"user";
const NEEDLE_ASSISTANT: &[u8] = b"assistant";

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SummaryFields {
    pub name: Option<String>,
    pub automatic_name: bool,
    pub first_message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScanMode {
    SummaryOnly,
    FullDetails,
}

fn trim_line_bytes(mut raw: &[u8]) -> &[u8] {
    while let Some(&b) = raw.last() {
        if matches!(b, b'\n' | b'\r' | b' ' | b'\t') {
            raw = &raw[..raw.len() - 1];
        } else {
            break;
        }
    }
    while let Some(&b) = raw.first() {
        if matches!(b, b' ' | b'\t') {
            raw = &raw[1..];
        } else {
            break;
        }
    }
    raw
}

/// Fast Horspool-style substring search on raw bytes (zero extra dependencies).
pub(crate) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let nlen = needle.len();
    let hlen = haystack.len();
    if nlen == 0 {
        return true;
    }
    if hlen < nlen {
        return false;
    }
    let last = nlen - 1;
    let last_byte = needle[last];
    let mut skip = [nlen; 256];
    for (i, &b) in needle[..last].iter().enumerate() {
        skip[b as usize] = last - i;
    }
    let mut i = 0;
    while i + nlen <= hlen {
        let end = haystack[i + last];
        if end == last_byte && &haystack[i..i + nlen] == needle {
            return true;
        }
        i += skip[end as usize];
    }
    false
}

/// True if `raw` contains a JSON `\u006X` or `\u007X` escape (lowercase ASCII `a`..=`z`, the only characters
/// present in `session`, `role`, `user`, `assistant`). Uses 4-byte-stride Horspool over `\u00`.
fn has_lower_ascii_unicode_escape(raw: &[u8]) -> bool {
    let len = raw.len();
    let mut i = 0;
    while i + 5 < len {
        let end = raw[i + 3];
        if end == b'0'
            && raw[i] == b'\\'
            && raw[i + 1] == b'u'
            && raw[i + 2] == b'0'
            && matches!(raw[i + 4], b'6' | b'7')
        {
            return true;
        }
        i += match end {
            b'0' => 1,
            b'u' => 2,
            b'\\' => 3,
            _ => 4,
        };
    }
    false
}

/// Mathematically sound necessary condition for a JSONL line to affect `DetailsAcc`.
fn line_could_match(raw: &[u8], mode: ScanMode, need_first: bool) -> bool {
    if contains_bytes(raw, NEEDLE_SESSION) {
        return true;
    }
    match mode {
        ScanMode::SummaryOnly => {
            if need_first && contains_bytes(raw, NEEDLE_USER) && contains_bytes(raw, NEEDLE_ROLE) {
                return true;
            }
        }
        ScanMode::FullDetails => {
            if contains_bytes(raw, NEEDLE_ROLE)
                && (contains_bytes(raw, NEEDLE_USER) || contains_bytes(raw, NEEDLE_ASSISTANT))
            {
                return true;
            }
        }
    }
    has_lower_ascii_unicode_escape(raw)
}

fn apply_line(acc: &mut DetailsAcc, raw: &[u8], mode: ScanMode) {
    let trimmed = trim_line_bytes(raw);
    if trimmed.is_empty() || !line_could_match(trimmed, mode, acc.needs_first_message()) {
        return;
    }
    let line = String::from_utf8_lossy(trimmed);
    let Ok(parsed) = serde_json::from_str::<Value>(&line) else {
        return;
    };
    let mut mutations = match parsed {
        Value::Array(items) => items,
        other => vec![other],
    };
    mutations.iter_mut().for_each(codec::rename_legacy);
    for m in mutations.iter().filter(|m| m.is_object()) {
        acc.apply_mutation_mode(m, mode == ScanMode::SummaryOnly);
    }
}

fn shrink_if_oversized(buf: &mut Vec<u8>) {
    if buf.capacity() > MAX_RETAINED_LINE_BUF {
        *buf = Vec::with_capacity(READ_BUF_CAPACITY);
    }
}

fn parse_header_line(raw: &[u8], path: &Path, modified_at: f64) -> Option<Metadata> {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    let line = String::from_utf8_lossy(trimmed);
    match codec::parse_header(&line).ok()? {
        ParsedHeader::V4(header) => Some(metadata_from_header(&header, path, modified_at)),
        ParsedHeader::V3(header) => Some(metadata_from_header(&normalize_header(&header), path, modified_at)),
    }
}

fn scan_reader_lines(reader: &mut BufReader<File>, mode: ScanMode, buf: &mut Vec<u8>) -> DetailsAcc {
    let mut acc = DetailsAcc::default();
    loop {
        buf.clear();
        match reader.read_until(b'\n', buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => apply_line(&mut acc, buf, mode),
        }
    }
    shrink_if_oversized(buf);
    acc
}

/// Read `path` in a single pass: parse header on line 0, and if `want_summary(&meta)` is true, continue scanning the
/// body on the same `BufReader` for summary fields (`name`, `automatic_name`, `first_message`).
pub(crate) fn scan_header_and_optional_summary(
    path: &Path,
    modified_at: f64,
    want_summary: impl FnOnce(&Metadata) -> bool,
    buf: &mut Vec<u8>,
) -> Option<(Metadata, Option<SummaryFields>)> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
    buf.clear();
    if reader.read_until(b'\n', buf).ok()? == 0 {
        return None;
    }
    let meta = parse_header_line(buf, path, modified_at)?;
    if !want_summary(&meta) {
        shrink_if_oversized(buf);
        return Some((meta, None));
    }
    let summary = scan_reader_lines(&mut reader, ScanMode::SummaryOnly, buf).into_summary();
    Some((meta, Some(summary)))
}

fn scan_file_acc(path: &Path, mode: ScanMode, buf: &mut Vec<u8>) -> DetailsAcc {
    let Ok(file) = File::open(path) else {
        return DetailsAcc::default();
    };
    let mut reader = BufReader::with_capacity(READ_BUF_CAPACITY, file);
    scan_reader_lines(&mut reader, mode, buf)
}

/// Scan `path` for summary fields only (`name`, `automatic_name`, `first_message`).
pub(crate) fn scan_file_summary(path: &Path, buf: &mut Vec<u8>) -> SummaryFields {
    scan_file_acc(path, ScanMode::SummaryOnly, buf).into_summary()
}

/// Scan `path` for full `SessionDetails`.
pub(crate) fn scan_file_details(path: &Path, buf: &mut Vec<u8>) -> SessionDetails {
    scan_file_acc(path, ScanMode::FullDetails, buf).into_details()
}

/// Scan an in-memory session JSONL string for full `SessionDetails` using the same byte prefilter.
pub(crate) fn scan_text_details(text: &str) -> SessionDetails {
    let mut acc = DetailsAcc::default();
    for line in text.split('\n') {
        apply_line(&mut acc, line.as_bytes(), ScanMode::FullDetails);
    }
    acc.into_details()
}
