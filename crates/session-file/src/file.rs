//! The session JSONL file: parsing, loading with repair, version migrations, header discovery,
//! and listing sessions in a directory.

use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};

use serde_json::Value;

use crate::context::{entry_type, field};
use crate::env::Env;
use crate::js;
use crate::paths::{normalize_path, resolve_path};
use jsrt::path::join;

pub const CURRENT_SESSION_VERSION: u64 = 3;
/// Header discovery reads at most this many bytes before giving up on a file.
const MAX_SESSION_HEADER_SCAN_BYTES: u64 = 1024 * 1024;

/// One parsed line, as `JSON.parse` would accept it; falsy values (`null`, `0`, `false`, `""`) are skipped.
fn parse_line(line: &str) -> Option<Value> {
    if jsrt::string::trim(line).is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|v| jsrt::value::truthy(Some(v)))
}

/// `parseSessionEntries`: every non-blank line that parses as JSON (malformed lines are skipped).
pub fn parse_session_entries(content: &str) -> Vec<Value> {
    jsrt::string::trim(content)
        .split('\n')
        .filter(|line| !jsrt::string::trim(line).is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn is_header(entry: &Value) -> bool {
    entry_type(entry) == Some("session") && entry.get("id").is_some_and(Value::is_string)
}

fn lossy(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn read_entries_from_reader(reader: &mut BufReader<File>) -> io::Result<(Vec<Value>, bool)> {
    let mut entries = Vec::new();
    let mut line = Vec::with_capacity(4096);
    let mut pending = false;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let complete = line.last() == Some(&b'\n');
        let raw = if complete { &line[..line.len() - 1] } else { &line };
        let text = lossy(raw);
        pending = !complete;
        entries.extend(parse_line(&text));
    }
    Ok((entries, pending))
}

/// `loadEntriesFromFile`: all parsed lines of a session file, or nothing when the first parsed line
/// is not a session header. A missing file is empty. When the file is a session whose last line
/// lacks a newline, a newline is appended so the next append starts a new line.
pub fn load_entries_from_file(env: &dyn Env, path: &str) -> io::Result<Vec<Value>> {
    let path = normalize_path(env, path);
    let file = match File::open(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut reader = BufReader::with_capacity(1024 * 1024, file);
    let (entries, pending) = read_entries_from_reader(&mut reader)?;
    if entries.first().is_none_or(|header| !is_header(header)) {
        return Ok(Vec::new());
    }
    if pending {
        OpenOptions::new().append(true).open(&path)?.write_all(b"\n")?;
    }
    Ok(entries)
}

/// Why a bounded header scan stopped without an answer.
#[derive(Debug)]
pub enum HeaderScanError {
    Io(io::Error),
    /// The first parsed line did not end within [`MAX_SESSION_HEADER_SCAN_BYTES`].
    ScanLimit,
}

/// `undefined` (keep scanning), `null` (not a session), or the header.
fn header_candidate(line: &[u8]) -> Option<Option<Value>> {
    let entry = parse_line(&lossy(line))?;
    Some(is_header(&entry).then_some(entry))
}

/// `readSessionHeader`: the header from the first parsed line, reading at most
/// [`MAX_SESSION_HEADER_SCAN_BYTES`] (plus one byte to tell a file that ends there from a longer one).
pub fn read_session_header(path: &str) -> Result<Option<Value>, HeaderScanError> {
    let mut file = File::open(path).map_err(HeaderScanError::Io)?;
    let mut reader = BufReader::new((&mut file).take(MAX_SESSION_HEADER_SCAN_BYTES));
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line).map_err(HeaderScanError::Io)?;
        if line.last() == Some(&b'\n') {
            if let Some(header) = header_candidate(&line[..line.len() - 1]) {
                return Ok(header);
            }
            continue;
        }
        let mut probe = [0u8; 1];
        let at_limit = reader.into_inner().limit() == 0;
        if at_limit && file.read(&mut probe).map_err(HeaderScanError::Io)? != 0 {
            return Err(HeaderScanError::ScanLimit);
        }
        return Ok(header_candidate(&line).flatten());
    }
}

/// Discovery is best-effort: unreadable or oversized files are not sessions.
pub(crate) fn discovery_header(path: &str) -> Option<Value> {
    read_session_header(path).ok().flatten()
}

pub(crate) fn header_cwd(header: &Value) -> Option<&str> {
    header.get("cwd").and_then(Value::as_str)
}

pub(crate) fn cwd_matches(env: &dyn Env, cwd: Option<&str>, resolved_cwd: &str) -> bool {
    cwd.is_some_and(|cwd| !cwd.is_empty() && resolve_path(env, cwd) == resolved_cwd)
}

/// File names in a directory in byte order, as Node's `readdir` (libuv scandir) returns them.
pub(crate) fn read_dir_sorted(dir: &str) -> io::Result<Vec<String>> {
    let mut names: Vec<String> = fs::read_dir(dir)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<io::Result<_>>()?;
    names.sort();
    Ok(names)
}

fn mtime_ms(meta: &fs::Metadata) -> io::Result<f64> {
    Ok(jsrt::date::mtime_ms(meta.modified()?))
}

/// `findMostRecentSession`: the most recently modified `.jsonl` session in `dir`, optionally only
/// sessions started in `cwd`. Any directory or stat error makes the lookup unavailable (`None`).
pub fn find_most_recent_session(env: &dyn Env, dir: &str, cwd: Option<&str>) -> Option<String> {
    let dir = normalize_path(env, dir);
    let resolved_cwd = cwd.filter(|c| !c.is_empty()).map(|cwd| resolve_path(env, cwd));
    let mut files = Vec::new();
    for name in read_dir_sorted(&dir).ok()? {
        if name.ends_with(".jsonl") {
            let path = join(&[&dir, &name]);
            let mtime = mtime_ms(&fs::metadata(&path).ok()?).ok()?;
            files.push((path, mtime));
        }
    }
    js::sort_by(&mut files, |a, b| b.1 - a.1);
    files.into_iter().map(|(path, _)| path).find(|path| {
        discovery_header(path).is_some_and(|header| {
            resolved_cwd
                .as_deref()
                .is_none_or(|resolved| cwd_matches(env, header_cwd(&header), resolved))
        })
    })
}

/// Generates an 8-character entry id not in use (`generateId`); after 100 collisions, a full UUID.
pub(crate) fn generate_id(env: &mut dyn Env, in_use: impl Fn(&str) -> bool) -> String {
    for _ in 0..100 {
        let id: String = env.random_uuid().chars().take(8).collect();
        if !in_use(&id) {
            return id;
        }
    }
    env.random_uuid()
}

/// v1 → v2: give every entry an id and chain `parentId`s in file order; compaction
/// `firstKeptEntryIndex` (an index into the file) becomes `firstKeptEntryId`.
fn migrate_v1_to_v2(entries: &mut [Value], env: &mut dyn Env) {
    let mut prev: Option<Value> = None;
    for i in 0..entries.len() {
        let Value::Object(entry) = &mut entries[i] else {
            continue;
        };
        if entry.get("type").and_then(Value::as_str) == Some("session") {
            entry.insert("version".into(), 2.into());
            continue;
        }
        let id = Value::from(generate_id(env, |_| false));
        entry.insert("id".into(), id.clone());
        entry.insert("parentId".into(), prev.replace(id).unwrap_or(Value::Null));
        if entry.get("type").and_then(Value::as_str) != Some("compaction") {
            continue;
        }
        let Some(index) = entry.get("firstKeptEntryIndex").and_then(Value::as_f64) else {
            continue;
        };
        let target = (index >= 0.0 && index.fract() == 0.0)
            .then(|| entries.get(index as usize))
            .flatten()
            .filter(|t| entry_type(t) != Some("session"))
            .map(|t| t.get("id").cloned());
        let Value::Object(entry) = &mut entries[i] else {
            continue;
        };
        match target {
            Some(Some(id)) => {
                entry.insert("firstKeptEntryId".into(), id);
            }
            Some(None) => {
                entry.shift_remove("firstKeptEntryId");
            }
            None => {}
        }
        entry.shift_remove("firstKeptEntryIndex");
    }
}

/// v2 → v3: the `hookMessage` role is now `custom`.
fn migrate_v2_to_v3(entries: &mut [Value]) {
    for entry in entries.iter_mut() {
        match entry_type(entry) {
            Some("session") => entry["version"] = 3.into(),
            Some("message") => {
                if let Some(Value::Object(message)) = entry.get_mut("message")
                    && message.get("role").and_then(Value::as_str) == Some("hookMessage")
                {
                    message.insert("role".into(), "custom".into());
                }
            }
            _ => {}
        }
    }
}

/// `migrateToCurrentVersion`: brings entries to [`CURRENT_SESSION_VERSION`] in place. The version
/// comes from the first header (absent: 1). Returns whether anything ran.
pub fn migrate_session_entries(entries: &mut [Value], env: &mut dyn Env) -> bool {
    let header = entries.iter().find(|e| entry_type(e) == Some("session"));
    let version = match header.and_then(|h| h.get("version")) {
        None | Some(Value::Null) => 1.0,
        Some(v) => jsrt::value::number(v),
    };
    if version >= CURRENT_SESSION_VERSION as f64 {
        return false;
    }
    if version < 2.0 {
        migrate_v1_to_v2(entries, env);
    }
    if version < 3.0 {
        migrate_v2_to_v3(entries);
    }
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionInfo {
    pub path: String,
    pub id: String,
    /// Working directory the session started in; empty for old sessions.
    pub cwd: String,
    pub name: Option<String>,
    pub parent_session_path: Option<String>,
    /// Header timestamp in ms; `None` for an invalid date.
    pub created: Option<i64>,
    /// Latest user/assistant activity, else the header time, else the file mtime (ms).
    pub modified: Option<i64>,
    pub message_count: usize,
    pub first_message: String,
    pub all_messages_text: String,
}

fn text_content(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => Some(s.clone()),
        Value::Array(blocks) => {
            let mut texts = Vec::new();
            for block in blocks {
                let Value::Object(block) = block else { return None };
                if block.get("type").and_then(Value::as_str) == Some("text") {
                    texts.push(js::join_string(block.get("text")));
                }
            }
            Some(texts.join(" "))
        }
        _ => None,
    }
}

#[derive(Default)]
struct SessionInfoBuilder {
    header: Option<Value>,
    message_count: usize,
    first_message: String,
    all_messages: Vec<String>,
    name: Option<String>,
    last_activity: Option<f64>,
}

impl SessionInfoBuilder {
    fn feed_line(&mut self, raw: &[u8]) -> Option<()> {
        let Some(entry) = parse_line(&lossy(raw)) else {
            return Some(());
        };
        if self.header.is_none() {
            if entry_type(&entry) != Some("session") {
                return None;
            }
            self.header = Some(entry);
            return Some(());
        }
        match entry_type(&entry) {
            Some("session_info") => self.feed_session_info(&entry),
            Some("message") => self.feed_message(&entry),
            _ => Some(()),
        }
    }

    fn feed_session_info(&mut self, entry: &Value) -> Option<()> {
        self.name = match entry.get("name") {
            None | Some(Value::Null) => None,
            Some(Value::String(n)) => Some(jsrt::string::trim(n).to_string()).filter(|n| !n.is_empty()),
            Some(_) => return None,
        };
        Some(())
    }

    fn feed_message(&mut self, entry: &Value) -> Option<()> {
        self.message_count += 1;
        let message = match entry.get("message") {
            None | Some(Value::Null) => return None,
            Some(Value::Object(message)) => message,
            Some(_) => return Some(()),
        };
        let role = message.get("role").and_then(Value::as_str);
        if !message.contains_key("content") || !matches!(role, Some("user" | "assistant")) {
            return Some(());
        }
        self.record_activity(entry, message);
        let text = text_content(message.get("content"))?;
        if !text.is_empty() {
            if self.first_message.is_empty() && role == Some("user") {
                self.first_message.clone_from(&text);
            }
            self.all_messages.push(text);
        }
        Some(())
    }

    fn record_activity(&mut self, entry: &Value, message: &serde_json::Map<String, Value>) {
        let activity = match message.get("timestamp") {
            Some(Value::Number(n)) => n.as_f64(),
            _ => js::date_value(entry.get("timestamp")).map(|t| t as f64),
        };
        if let Some(t) = activity {
            self.last_activity = Some(self.last_activity.unwrap_or(0.0).max(t));
        }
    }

    fn finish(self, path: &str, mtime: f64) -> Option<SessionInfo> {
        let header = self.header?;
        let header_time = match header.get("timestamp") {
            Some(Value::String(s)) => jsrt::date::parse_date(s),
            _ => None,
        };
        let modified = match self.last_activity {
            Some(t) if t > 0.0 => jsrt::date::time_clip(t),
            _ => header_time.or_else(|| jsrt::date::time_clip(mtime)),
        };
        Some(SessionInfo {
            path: path.to_string(),
            // ponytail: a non-string header id is listed by upstream; skip such files here.
            id: header.get("id")?.as_str()?.to_string(),
            cwd: header_cwd(&header).unwrap_or_default().to_string(),
            name: self.name,
            parent_session_path: header.get("parentSession").and_then(Value::as_str).map(str::to_string),
            created: js::date_value(header.get("timestamp")),
            modified,
            message_count: self.message_count,
            first_message: if self.first_message.is_empty() {
                "(no messages)".to_string()
            } else {
                self.first_message
            },
            all_messages_text: self.all_messages.join(" "),
        })
    }
}

/// `buildSessionInfo`. `None` when the file is not a session or holds data upstream would throw on.
fn build_session_info(path: &str, mtime: Option<f64>) -> Option<SessionInfo> {
    let mtime = match mtime {
        Some(m) => m,
        None => mtime_ms(&fs::metadata(path).ok()?).ok()?,
    };
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut builder = SessionInfoBuilder::default();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).ok()? == 0 {
            break;
        }
        let chunk = buf.strip_suffix(b"\n").unwrap_or(&buf);
        for raw in chunk.split(|b| *b == b'\r') {
            builder.feed_line(raw)?;
        }
    }
    builder.finish(path, mtime)
}

fn sort_session_infos(sessions: &mut [SessionInfo]) {
    let ms = |t: Option<i64>| t.map_or(f64::NAN, |t| t as f64);
    js::sort_by(sessions, |a, b| ms(b.modified) - ms(a.modified));
}

/// `listSessionsFromDir`: every session in `dir`, in reverse file-name order (unsorted by activity).
fn list_dir(dir: &str) -> Vec<SessionInfo> {
    let Ok(mut names) = read_dir_sorted(dir) else {
        return Vec::new();
    };
    names.retain(|n| n.ends_with(".jsonl"));
    names.sort_by(|a, b| jsrt::collate::locale_compare(b, a));
    names
        .iter()
        .filter_map(|name| build_session_info(&join(&[dir, name]), None))
        .collect()
}

/// A cwd as a session directory name: `--<cwd without its leading slash, / \\ : as ->--`.
fn encode_cwd(cwd: &str) -> String {
    let trimmed = cwd.strip_prefix(['/', '\\']).unwrap_or(cwd);
    format!("--{}--", trimmed.replace(['/', '\\', ':'], "-"))
}

/// `getDefaultSessionDir` without creating it: `<agent>/sessions/<encoded resolved cwd>`.
pub fn default_session_dir_path(env: &dyn Env, cwd: &str, agent_dir: &str) -> String {
    join(&[
        &resolve_path(env, agent_dir),
        "sessions",
        &encode_cwd(&resolve_path(env, cwd)),
    ])
}

/// `migrateSessionsFromAgentRoot` (src/migrations.ts): v0.30.0 wrote sessions straight into the
/// agent dir; move each `<agent>/*.jsonl` whose first line is a header with a cwd into that cwd's
/// session dir. Files that do not qualify, or whose target exists, stay where they are.
pub fn migrate_sessions_from_agent_root(agent_dir: &str) {
    let Ok(names) = read_dir_sorted(agent_dir) else { return };
    for name in names.into_iter().filter(|n| n.ends_with(".jsonl")) {
        let _ = move_root_session(agent_dir, &name);
    }
}

fn move_root_session(agent_dir: &str, name: &str) -> Option<()> {
    let file = join(&[agent_dir, name]);
    let bytes = fs::read(&file).ok()?;
    let content = lossy(&bytes);
    let first_line = content
        .split('\n')
        .next()
        .filter(|l| !jsrt::string::trim(l).is_empty())?;
    let header: Value = serde_json::from_str(first_line).ok()?;
    if entry_type(&header) != Some("session") {
        return None;
    }
    let cwd = header.get("cwd")?.as_str().filter(|c| !c.is_empty())?;
    let dir = join(&[agent_dir, "sessions", &encode_cwd(cwd)]);
    fs::create_dir_all(&dir).ok()?;
    let target = join(&[&dir, name]);
    if fs::exists(&target).unwrap_or(false) {
        return None;
    }
    fs::rename(&file, &target).ok()
}

/// `getDefaultSessionDir`: the default session directory for `cwd`, created if missing.
pub fn default_session_dir(env: &dyn Env, cwd: &str, agent_dir: &str) -> io::Result<String> {
    let dir = default_session_dir_path(env, cwd, agent_dir);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The directory a static lookup uses, and whether it must filter sessions by cwd: a custom
/// directory other than the cwd's default holds sessions from many projects.
pub(crate) fn lookup_dir(env: &dyn Env, cwd: &str, session_dir: Option<&str>) -> io::Result<(String, bool)> {
    let agent_dir = env.agent_dir();
    Ok(match session_dir {
        Some(dir) => {
            let dir = normalize_path(env, dir);
            let filter = dir != default_session_dir_path(env, cwd, &agent_dir);
            (dir, filter)
        }
        None => (default_session_dir(env, cwd, &agent_dir)?, false),
    })
}

/// `SessionManager.list`: sessions for `cwd`, newest activity first.
pub fn list_sessions(env: &dyn Env, cwd: &str, session_dir: Option<&str>) -> io::Result<Vec<SessionInfo>> {
    let (dir, filter) = lookup_dir(env, cwd, session_dir)?;
    let resolved_cwd = resolve_path(env, cwd);
    let mut sessions = list_dir(&dir);
    sessions.retain(|s| !filter || cwd_matches(env, Some(&s.cwd), &resolved_cwd));
    sort_session_infos(&mut sessions);
    Ok(sessions)
}

/// `SessionManager.listAll`: every session in a flat `session_dir`, or with `None` in every
/// project directory under `<agent>/sessions`; newest activity first.
pub fn list_all_sessions(env: &dyn Env, session_dir: Option<&str>) -> Vec<SessionInfo> {
    if let Some(dir) = session_dir {
        let mut sessions = list_dir(&normalize_path(env, dir));
        sort_session_infos(&mut sessions);
        return sessions;
    }
    let sessions_dir = join(&[&env.agent_dir(), "sessions"]);
    let Ok(dirs) = read_dir_sorted(&sessions_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<(String, Option<f64>)> = Vec::new();
    for name in dirs {
        let dir = join(&[&sessions_dir, &name]);
        let is_dir = fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() || m.file_type().is_symlink());
        if !is_dir {
            continue;
        }
        for file in read_dir_sorted(&dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|f| f.ends_with(".jsonl"))
        {
            let path = join(&[&dir, &file]);
            let mtime = fs::metadata(&path).ok().and_then(|m| mtime_ms(&m).ok());
            candidates.push((path, mtime));
        }
    }
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    js::sort_by(&mut candidates, |a, b| {
        let by_mtime = b.1.unwrap_or(f64::NEG_INFINITY) - a.1.unwrap_or(f64::NEG_INFINITY);
        if by_mtime != 0.0 && !by_mtime.is_nan() {
            return by_mtime;
        }
        match jsrt::collate::locale_compare(&base(&b.0), &base(&a.0)) {
            std::cmp::Ordering::Less => -1.0,
            std::cmp::Ordering::Equal => 0.0,
            std::cmp::Ordering::Greater => 1.0,
        }
    });
    let mut sessions: Vec<SessionInfo> = candidates
        .into_iter()
        .filter_map(|(path, mtime)| build_session_info(&path, mtime))
        .collect();
    sort_session_infos(&mut sessions);
    sessions
}

/// `SessionManager.findById`: the file whose header has exactly `id`, without reading bodies.
pub fn find_session_by_id(env: &dyn Env, cwd: &str, id: &str, session_dir: Option<&str>) -> Option<String> {
    let (dir, filter) = lookup_dir(env, cwd, session_dir).ok()?;
    let resolved_cwd = resolve_path(env, cwd);
    read_dir_sorted(&dir)
        .ok()?
        .into_iter()
        .filter(|f| f.ends_with(".jsonl"))
        .find_map(|file| {
            let path = join(&[&dir, &file]);
            let header = discovery_header(&path)?;
            let matches = field(&header, "id").and_then(Value::as_str) == Some(id)
                && (!filter || cwd_matches(env, header_cwd(&header), &resolved_cwd));
            matches.then_some(path)
        })
}
