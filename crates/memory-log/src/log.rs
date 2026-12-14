use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::types::{Error, Event, NewEvent, Result};

const OFFSET_WIDTH: usize = size_of::<u64>();

/// L2 immutable append-only JSONL event log with per-session byte-offset index.
pub(crate) struct EventLog {
    sessions_dir: PathBuf,
}

impl EventLog {
    pub(crate) fn open(root: &Path) -> Result<Self> {
        let sessions_dir = root.join("sessions");
        fs::create_dir_all(&sessions_dir)?;
        Ok(Self { sessions_dir })
    }

    pub(crate) fn append(&self, session_id: &str, input: NewEvent) -> Result<Event> {
        let mut written = self.append_batch(session_id, vec![input])?;
        written.pop().ok_or_else(|| Error::CorruptLog {
            session_id: session_id.to_string(),
            detail: "append_batch returned empty".to_string(),
        })
    }

    pub(crate) fn append_batch(&self, session_id: &str, inputs: Vec<NewEvent>) -> Result<Vec<Event>> {
        validate_session_id(session_id)?;
        if inputs.is_empty() {
            return Ok(Vec::new());
        }

        let log_path = self.log_path(session_id);
        let idx_path = self.idx_path(session_id);
        let offsets = self.load_or_rebuild_offsets(session_id)?;
        let start_seq = offsets.len() as u64;

        let mut log_file = OpenOptions::new().create(true).append(true).open(&log_path)?;
        let mut cursor = log_file.seek(SeekFrom::End(0))?;
        let mut log_buf = Vec::new();
        let mut idx_buf = Vec::with_capacity(inputs.len() * OFFSET_WIDTH);
        let mut stored = Vec::with_capacity(inputs.len());

        for (seq, input) in (start_seq..).zip(inputs) {
            let event = Event {
                seq,
                ts_ms: input.ts_ms,
                role: input.role,
                kind: input.kind,
                text: input.text,
                meta: input.meta,
            };

            let line = serde_json::to_string(&event)?;
            idx_buf.extend_from_slice(&cursor.to_le_bytes());
            log_buf.extend_from_slice(line.as_bytes());
            log_buf.push(b'\n');
            cursor += (line.len() + 1) as u64;
            stored.push(event);
        }

        log_file.write_all(&log_buf)?;
        log_file.flush()?;

        let mut idx_file = OpenOptions::new().create(true).append(true).open(&idx_path)?;
        idx_file.write_all(&idx_buf)?;
        idx_file.flush()?;

        Ok(stored)
    }

    pub(crate) fn has_session(&self, session_id: &str) -> Result<bool> {
        validate_session_id(session_id)?;
        Ok(self.log_path(session_id).is_file())
    }

    pub(crate) fn event_count(&self, session_id: &str) -> Result<u64> {
        validate_session_id(session_id)?;
        let log_path = self.log_path(session_id);
        if !log_path.is_file() {
            return Ok(0);
        }

        let idx_path = self.idx_path(session_id);
        if let Some(count) = fast_valid_idx_count(&log_path, &idx_path)? {
            return Ok(count);
        }

        let offsets = self.load_or_rebuild_offsets(session_id)?;
        Ok(offsets.len() as u64)
    }

    pub(crate) fn read_range(&self, session_id: &str, from_seq: u64, to_seq: u64) -> Result<Vec<Event>> {
        validate_session_id(session_id)?;
        if from_seq > to_seq {
            return Ok(Vec::new());
        }

        let log_path = self.log_path(session_id);
        if !log_path.is_file() {
            return Ok(Vec::new());
        }

        let offsets = self.load_or_rebuild_offsets(session_id)?;
        let Ok(start_idx) = usize::try_from(from_seq) else {
            return Ok(Vec::new());
        };
        if start_idx >= offsets.len() {
            return Ok(Vec::new());
        }

        let end_idx = usize::try_from(to_seq)
            .unwrap_or(usize::MAX)
            .min(offsets.len().saturating_sub(1));

        let mut file = File::open(&log_path)?;
        file.seek(SeekFrom::Start(offsets[start_idx]))?;
        let mut reader = BufReader::new(file);

        let count = end_idx - start_idx + 1;
        let mut events = Vec::with_capacity(count);
        let mut line = String::new();

        for offset_idx in start_idx..=end_idx {
            line.clear();
            let bytes = reader.read_line(&mut line)?;
            if bytes == 0 {
                return Err(Error::CorruptLog {
                    session_id: session_id.to_string(),
                    detail: format!("unexpected EOF at seq {offset_idx}"),
                });
            }
            let event: Event = serde_json::from_str(line.trim_end())?;
            events.push(event);
        }

        Ok(events)
    }

    pub(crate) fn read_session(&self, session_id: &str) -> Result<Vec<Event>> {
        validate_session_id(session_id)?;
        let log_path = self.log_path(session_id);
        if !log_path.is_file() {
            return Ok(Vec::new());
        }

        let file = File::open(&log_path)?;
        let reader = BufReader::new(file);
        let mut events = Vec::new();

        for line_result in reader.lines() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }
            let event: Event = serde_json::from_str(&line)?;
            events.push(event);
        }

        Ok(events)
    }

    pub(crate) fn list_session_ids(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry_result in fs::read_dir(&self.sessions_dir)? {
            let entry = entry_result?;
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|name| name.to_str()) {
                ids.push(stem.to_string());
            }
        }
        ids.sort();
        Ok(ids)
    }

    fn log_path(&self, session_id: &str) -> PathBuf {
        self.sessions_dir.join(format!("{session_id}.jsonl"))
    }

    fn idx_path(&self, session_id: &str) -> PathBuf {
        self.sessions_dir.join(format!("{session_id}.idx"))
    }

    fn load_or_rebuild_offsets(&self, session_id: &str) -> Result<Vec<u64>> {
        let log_path = self.log_path(session_id);
        if !log_path.is_file() {
            return Ok(Vec::new());
        }

        let idx_path = self.idx_path(session_id);
        if let Some(offsets) = read_offsets_if_valid(&log_path, &idx_path)? {
            return Ok(offsets);
        }

        rebuild_offsets(session_id, &log_path, &idx_path)
    }
}

pub(crate) fn validate_session_id(session_id: &str) -> Result<()> {
    if session_id.is_empty() || session_id.contains("..") {
        return Err(Error::InvalidSessionId(session_id.to_string()));
    }

    let valid = session_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !valid {
        return Err(Error::InvalidSessionId(session_id.to_string()));
    }

    Ok(())
}

fn parse_strict_offsets(raw: &[u8], log_len: u64) -> Option<Vec<u64>> {
    let (chunks, remainder) = raw.as_chunks::<OFFSET_WIDTH>();
    if !remainder.is_empty() || (log_len > 0 && chunks.is_empty()) {
        return None;
    }
    let mut offsets = Vec::with_capacity(chunks.len());
    let mut prev: Option<u64> = None;
    for chunk in chunks {
        let offset = u64::from_le_bytes(*chunk);
        if offset >= log_len || prev.is_some_and(|p| offset <= p) {
            return None;
        }
        prev = Some(offset);
        offsets.push(offset);
    }
    Some(offsets)
}

fn read_offsets_if_valid(log_path: &Path, idx_path: &Path) -> Result<Option<Vec<u64>>> {
    if !idx_path.is_file() {
        return Ok(None);
    }
    let mut raw = Vec::new();
    File::open(idx_path)?.read_to_end(&mut raw)?;
    let log_len = fs::metadata(log_path)?.len();
    let Some(offsets) = parse_strict_offsets(&raw, log_len) else {
        return Ok(None);
    };
    let tail_ok = match offsets.last() {
        Some(&last) => idx_tail_covers_log(log_path, last, log_len)?,
        None => true,
    };
    Ok(tail_ok.then_some(offsets))
}

fn fast_valid_idx_count(log_path: &Path, idx_path: &Path) -> Result<Option<u64>> {
    let Ok(meta) = fs::metadata(idx_path) else {
        return Ok(None);
    };
    let len = meta.len();
    if len == 0 || !len.is_multiple_of(OFFSET_WIDTH as u64) {
        return Ok(None);
    }
    let log_len = fs::metadata(log_path)?.len();
    let mut idx_file = File::open(idx_path)?;
    idx_file.seek(SeekFrom::End(-(OFFSET_WIDTH as i64)))?;
    let mut tail = [0u8; OFFSET_WIDTH];
    idx_file.read_exact(&mut tail)?;
    let last_offset = u64::from_le_bytes(tail);
    if !idx_tail_covers_log(log_path, last_offset, log_len)? {
        return Ok(None);
    }
    Ok(Some(len / OFFSET_WIDTH as u64))
}

fn remaining_lines_blank(reader: &mut BufReader<File>) -> Result<bool> {
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(true);
        }
        if !line.trim().is_empty() {
            return Ok(false);
        }
    }
}

fn idx_tail_covers_log(log_path: &Path, last_offset: u64, log_len: u64) -> Result<bool> {
    if last_offset >= log_len {
        return Ok(false);
    }
    let mut file = File::open(log_path)?;
    file.seek(SeekFrom::Start(last_offset))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let first = reader.read_line(&mut line)?;
    if first == 0 || line.trim().is_empty() {
        return Ok(false);
    }
    if last_offset + first as u64 == log_len {
        return Ok(true);
    }
    remaining_lines_blank(&mut reader)
}

fn rebuild_offsets(session_id: &str, log_path: &Path, idx_path: &Path) -> Result<Vec<u64>> {
    let file = File::open(log_path)?;
    let mut reader = BufReader::new(file);
    let mut offsets = Vec::new();
    let mut raw_idx = Vec::new();
    let mut cursor = 0u64;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }

        if !line.trim().is_empty() {
            let _: Event = serde_json::from_str(line.trim_end()).map_err(|err| Error::CorruptLog {
                session_id: session_id.to_string(),
                detail: err.to_string(),
            })?;
            offsets.push(cursor);
            raw_idx.extend_from_slice(&cursor.to_le_bytes());
        }
        cursor += bytes as u64;
    }

    jsrt::fs::atomic_write(idx_path, &raw_idx)?;
    Ok(offsets)
}
