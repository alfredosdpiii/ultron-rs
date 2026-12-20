use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use ultron_json::{from_json_str, to_json_string};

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
        let start_seq = self.verified_event_count(session_id, &log_path, &idx_path)?;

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

            let line = to_json_string(&event);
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
        self.verified_event_count(session_id, &log_path, &idx_path)
    }

    pub(crate) fn open_session_reader(&self, session_id: &str) -> Result<Option<SessionLogReader>> {
        validate_session_id(session_id)?;
        let log_path = self.log_path(session_id);
        let log_file = match File::open(&log_path) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let log_len = log_file.metadata()?.len();
        let idx_path = self.idx_path(session_id);
        let (idx_file, count) = match open_valid_idx(&log_path, &idx_path, log_len)? {
            Some(valid) => valid,
            None => {
                let count = rebuild_offsets(session_id, &log_path, &idx_path)?.len() as u64;
                (File::open(&idx_path)?, count)
            }
        };
        Ok(Some(SessionLogReader {
            log_file,
            idx_file,
            log_len,
            count,
        }))
    }

    pub(crate) fn read_range(&self, session_id: &str, from_seq: u64, to_seq: u64) -> Result<Vec<Event>> {
        validate_session_id(session_id)?;
        if from_seq > to_seq {
            return Ok(Vec::new());
        }
        let Some(mut reader) = self.open_session_reader(session_id)? else {
            return Ok(Vec::new());
        };
        match reader.read_range(session_id, from_seq, to_seq) {
            Ok(events) => Ok(events),
            Err(_) => {
                // If an interior .idx entry was corrupt, rebuild the index once and retry.
                let log_path = self.log_path(session_id);
                let idx_path = self.idx_path(session_id);
                let offsets = rebuild_offsets(session_id, &log_path, &idx_path)?;
                let mut rebuilt = SessionLogReader {
                    log_file: File::open(&log_path)?,
                    idx_file: File::open(&idx_path)?,
                    log_len: fs::metadata(&log_path)?.len(),
                    count: offsets.len() as u64,
                };
                rebuilt.read_range(session_id, from_seq, to_seq)
            }
        }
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
            let event: Event = from_json_str(&line)?;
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

    fn verified_event_count(&self, session_id: &str, log_path: &Path, idx_path: &Path) -> Result<u64> {
        let log_len = match fs::metadata(log_path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Ok(0),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err.into()),
        };
        if let Some((_, count)) = open_valid_idx(log_path, idx_path, log_len)? {
            return Ok(count);
        }
        Ok(rebuild_offsets(session_id, log_path, idx_path)?.len() as u64)
    }
}

pub(crate) struct SessionLogReader {
    log_file: File,
    idx_file: File,
    log_len: u64,
    count: u64,
}

impl SessionLogReader {
    fn offset_at(&self, seq: u64) -> io::Result<u64> {
        let mut raw = [0u8; OFFSET_WIDTH];
        read_exact_at_pos(&self.idx_file, &mut raw, seq * OFFSET_WIDTH as u64)?;
        Ok(u64::from_le_bytes(raw))
    }

    fn event_bounds(&self, seq: u64) -> io::Result<(u64, u64)> {
        if seq + 1 < self.count {
            let mut raw = [0u8; OFFSET_WIDTH * 2];
            read_exact_at_pos(&self.idx_file, &mut raw, seq * OFFSET_WIDTH as u64)?;
            let start = le_word(&raw, 0);
            let end = le_word(&raw, 8);
            Ok((start, end))
        } else {
            Ok((self.offset_at(seq)?, self.log_len))
        }
    }

    /// Reads one event by sequence number using O(1) positioned `.idx` + `.jsonl` reads.
    pub(crate) fn read_event_into(
        &mut self,
        session_id: &str,
        seq: u64,
        buf: &mut Vec<u8>,
    ) -> Result<Option<Event>> {
        if seq >= self.count {
            return Ok(None);
        }
        let (start, end) = self.event_bounds(seq)?;
        if start >= self.log_len || end <= start || end > self.log_len {
            return Err(Error::CorruptLog {
                session_id: session_id.to_string(),
                detail: format!("invalid offset range {start}..{end} at seq {seq}"),
            });
        }
        let len = usize::try_from(end - start).map_err(|_| Error::CorruptLog {
            session_id: session_id.to_string(),
            detail: format!("event too large at seq {seq}"),
        })?;
        buf.resize(len, 0);
        read_exact_at_pos(&self.log_file, buf, start)?;
        let line = std::str::from_utf8(buf).map_err(|err| Error::CorruptLog {
            session_id: session_id.to_string(),
            detail: err.to_string(),
        })?;
        Ok(Some(from_json_str(line.trim_end())?))
    }

    fn read_range(&mut self, session_id: &str, from_seq: u64, to_seq: u64) -> Result<Vec<Event>> {
        if from_seq >= self.count {
            return Ok(Vec::new());
        }
        let end_seq = to_seq.min(self.count.saturating_sub(1));
        let start_off = self.offset_at(from_seq)?;
        if start_off >= self.log_len {
            return Err(Error::CorruptLog {
                session_id: session_id.to_string(),
                detail: format!("offset {start_off} past EOF at seq {from_seq}"),
            });
        }
        self.log_file.seek(SeekFrom::Start(start_off))?;
        let mut reader = BufReader::new(&self.log_file);
        let mut events = Vec::with_capacity(usize::try_from(end_seq - from_seq + 1).unwrap_or(0));
        let mut line = String::new();
        for seq in from_seq..=end_seq {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Err(Error::CorruptLog {
                    session_id: session_id.to_string(),
                    detail: format!("unexpected EOF at seq {seq}"),
                });
            }
            events.push(from_json_str(line.trim_end())?);
        }
        Ok(events)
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

fn le_word(raw: &[u8], at: usize) -> u64 {
    let mut word = [0u8; OFFSET_WIDTH];
    word.copy_from_slice(&raw[at..at + OFFSET_WIDTH]);
    u64::from_le_bytes(word)
}

#[cfg(unix)]
fn read_exact_at_pos(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    file.read_exact_at(buf, offset)
}

#[cfg(not(unix))]
fn read_exact_at_pos(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::Read;
    let mut clone = file.try_clone()?;
    clone.seek(SeekFrom::Start(offset))?;
    clone.read_exact(buf)
}

/// Validates `.idx` in O(1): checks alignment, non-empty when log is non-empty,
/// last offset < log_len, and that the last indexed line reaches EOF (no stale tail).
fn open_valid_idx(log_path: &Path, idx_path: &Path, log_len: u64) -> Result<Option<(File, u64)>> {
    let idx_file = match File::open(idx_path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    let idx_len = idx_file.metadata()?.len();
    if !idx_len.is_multiple_of(OFFSET_WIDTH as u64) {
        return Ok(None);
    }
    let count = idx_len / OFFSET_WIDTH as u64;
    if log_len > 0 && count == 0 {
        return Ok(None);
    }
    if count > 0 {
        let mut last_raw = [0u8; OFFSET_WIDTH];
        if read_exact_at_pos(&idx_file, &mut last_raw, (count - 1) * OFFSET_WIDTH as u64).is_err() {
            return Ok(None);
        }
        let last_offset = u64::from_le_bytes(last_raw);
        if !idx_tail_covers_log(log_path, last_offset, log_len)? {
            return Ok(None);
        }
    }
    Ok(Some((idx_file, count)))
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
            let _: Event = from_json_str(line.trim_end()).map_err(|err| Error::CorruptLog {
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
