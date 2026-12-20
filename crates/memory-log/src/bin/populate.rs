use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use memory_log::{BulkWriter, EventRef, NewEvent};
use ultron_json::{parse, JsonMap, JsonValue as Value};

const MAX_TOOL_CHARS: usize = 4096;
const MAX_TEXT_CHARS: usize = 32_768;
const MEMORANTADO_PAGE_SIZE: usize = 500;

type DynResult<T> = Result<T, Box<dyn std::error::Error>>;

struct ImportStats {
    agy_sessions: usize,
    agy_events: usize,
    ultron_sessions: usize,
    ultron_events: usize,
    memorantado_projects: usize,
    memorantado_memories: usize,
    memorantado_episodes: usize,
    cache_entries: usize,
    skipped_existing: usize,
}

fn main() {
    if let Err(err) = run() {
        eprintln!("memory-log-populate error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let home = env::var("HOME").unwrap_or_else(|_| "/home/bryan".to_string());
    let home_path = PathBuf::from(&home);

    let out_dir = path_arg(&home_path, "--out", ".ultron/agent/memory-log");
    let agy_dir = path_arg(&home_path, "--agy-dir", ".gemini/antigravity-cli/brain");
    let ultron_dir = path_arg(&home_path, "--ultron-dir", ".ultron/agent/sessions");
    let memorantado_addr = arg_value("--memorantado").unwrap_or_else(|| "127.0.0.1:3789".to_string());

    let mut writer = BulkWriter::open(&out_dir)?;
    let mut stats = ImportStats {
        agy_sessions: 0,
        agy_events: 0,
        ultron_sessions: 0,
        ultron_events: 0,
        memorantado_projects: 0,
        memorantado_memories: 0,
        memorantado_episodes: 0,
        cache_entries: 0,
        skipped_existing: 0,
    };

    if agy_dir.is_dir() {
        import_agy_sessions(&mut writer, &agy_dir, &mut stats)?;
    }
    if ultron_dir.is_dir() {
        import_ultron_sessions(&mut writer, &ultron_dir, &mut stats)?;
    }
    import_memorantado(&mut writer, &memorantado_addr, &mut stats)?;

    writer.flush()?;

    println!("Populated memory-log at {}", out_dir.display());
    println!(
        "  agy:         {} sessions, {} events",
        stats.agy_sessions, stats.agy_events
    );
    println!(
        "  ultron:      {} sessions, {} events",
        stats.ultron_sessions, stats.ultron_events
    );
    println!(
        "  memorantado: {} projects, {} memories, {} episodes",
        stats.memorantado_projects, stats.memorantado_memories, stats.memorantado_episodes
    );
    println!("  L0 cache:    {} entries", stats.cache_entries);
    if stats.skipped_existing > 0 {
        println!("  skipped:     {} already-imported sessions", stats.skipped_existing);
    }
    Ok(())
}

fn path_arg(home: &Path, flag: &str, default_rel: &str) -> PathBuf {
    arg_value(flag).map_or_else(|| home.join(default_rel), PathBuf::from)
}

fn arg_value(flag: &str) -> Option<String> {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == flag {
            return args.next();
        }
    }
    None
}

fn import_agy_sessions(
    writer: &mut BulkWriter,
    brain_dir: &Path,
    stats: &mut ImportStats,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut conv_dirs = Vec::new();
    for entry in fs::read_dir(brain_dir)? {
        let path = entry?.path();
        if path.is_dir() {
            conv_dirs.push(path);
        }
    }
    conv_dirs.sort();

    for conv_dir in conv_dirs {
        let transcript = conv_dir.join(".system_generated/logs/transcript.jsonl");
        if !transcript.is_file() {
            continue;
        }
        let Some(conv_name) = conv_dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let session_id = format!("agy-{}", sanitize_id(conv_name));
        if writer.has_session(&session_id)? {
            stats.skipped_existing += 1;
            continue;
        }

        let (events, summary) = parse_agy_transcript(&transcript)?;
        if events.is_empty() {
            continue;
        }
        let written = writer.append_batch(&session_id, events)?;
        if let Some(text) = summary {
            writer.set_session_summary(&session_id, text)?;
        }
        stats.agy_sessions += 1;
        stats.agy_events += written.len();
    }
    Ok(())
}

fn parse_agy_transcript(path: &Path) -> DynResult<(Vec<NewEvent>, Option<String>)> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut first_request: Option<String> = None;

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let Ok(record) = parse(&line) else {
            continue;
        };
        let Some(event) = convert_agy_record(&record) else {
            continue;
        };
        if first_request.is_none() && event.role == "user" {
            first_request = Some(truncate_chars(&event.text, 160));
        }
        events.push(event);
    }

    Ok((events, first_request))
}

fn convert_agy_record(record: &Value) -> Option<NewEvent> {
    let rec_type = record.get("type").and_then(Value::as_str)?;
    let ts_ms = record
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(jsrt::date::parse_date)
        .unwrap_or(0);

    let (role, kind, text) = match rec_type {
        "USER_INPUT" => {
            let raw = record.get("content").and_then(Value::as_str)?;
            let cleaned = extract_user_request(raw);
            if cleaned.is_empty() {
                return None;
            }
            ("user", "user_input", truncate_chars(cleaned, MAX_TEXT_CHARS))
        }
        "PLANNER_RESPONSE" => {
            if let Some(content) = record.get("content").and_then(Value::as_str)
                && !content.trim().is_empty()
            {
                ("assistant", "response", truncate_chars(content.trim(), MAX_TEXT_CHARS))
            } else if let Some(calls) = record.get("tool_calls").and_then(Value::as_array)
                && !calls.is_empty()
            {
                let summary = summarize_agy_tool_calls(calls);
                ("assistant", "tool_calls", summary)
            } else {
                return None;
            }
        }
        "GENERIC" => {
            let raw = record.get("content").and_then(Value::as_str)?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            ("tool", "tool_result", truncate_chars(trimmed, MAX_TOOL_CHARS))
        }
        _ => return None,
    };

    let mut meta = JsonMap::new();
    meta.insert("source".to_string(), Value::from("agy"));
    if let Some(model) = record.get("model").and_then(Value::as_str) {
        meta.insert("model".to_string(), Value::from(model));
    }

    Some(NewEvent {
        ts_ms,
        role: role.to_string(),
        kind: kind.to_string(),
        text,
        meta,
    })
}

fn extract_user_request(raw: &str) -> &str {
    if let Some(start) = raw.find("<USER_REQUEST>") {
        let after = &raw[start + "<USER_REQUEST>".len()..];
        if let Some(end) = after.find("</USER_REQUEST>") {
            return after[..end].trim();
        }
    }
    raw.trim()
}

fn summarize_agy_tool_calls(calls: &[Value]) -> String {
    let names: Vec<&str> = calls
        .iter()
        .filter_map(|call| call.get("name").and_then(Value::as_str))
        .collect();
    format!("tool_calls: {}", names.join(", "))
}

fn import_ultron_sessions(
    writer: &mut BulkWriter,
    sessions_dir: &Path,
    stats: &mut ImportStats,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut files = Vec::new();
    collect_jsonl_files(sessions_dir, &mut files)?;
    files.sort();

    for path in files {
        let stem = path.file_stem().and_then(|name| name.to_str()).unwrap_or("unknown");
        let fallback_id = format!("ultron-{}", sanitize_id(stem));

        let parsed = parse_ultron_session(&path)?;
        if parsed.events.is_empty() {
            continue;
        }
        let session_id = match parsed.header_id {
            Some(id) => format!("ultron-{}", sanitize_id(&id)),
            None => fallback_id,
        };
        if writer.has_session(&session_id)? {
            stats.skipped_existing += 1;
            continue;
        }

        let written = writer.append_batch(&session_id, parsed.events)?;
        if let Some(dir) = parsed.cwd {
            writer.set_session_summary(&session_id, format!("cwd: {dir}"))?;
        }
        stats.ultron_sessions += 1;
        stats.ultron_events += written.len();
    }
    Ok(())
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Box<dyn std::error::Error>> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            collect_jsonl_files(&path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
            out.push(path);
        }
    }
    Ok(())
}

struct ParsedUltronSession {
    header_id: Option<String>,
    cwd: Option<String>,
    events: Vec<NewEvent>,
}

fn parse_ultron_session(path: &Path) -> DynResult<ParsedUltronSession> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut header_id = None;
    let mut cwd = None;
    let mut events = Vec::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else {
            continue;
        };
        let Ok(record) = parse(&line) else {
            continue;
        };
        let Some(rec_type) = record.get("type").and_then(Value::as_str) else {
            continue;
        };
        if rec_type == "session" {
            header_id = record.get("id").and_then(Value::as_str).map(String::from);
            cwd = record.get("cwd").and_then(Value::as_str).map(String::from);
            continue;
        }
        if rec_type != "message" {
            continue;
        }
        if let Some(event) = convert_ultron_message(&record) {
            events.push(event);
        }
    }

    Ok(ParsedUltronSession { header_id, cwd, events })
}

fn convert_ultron_message(record: &Value) -> Option<NewEvent> {
    let message = record.get("message")?;
    let raw_role = message.get("role").and_then(Value::as_str)?;
    let role = match raw_role {
        "user" => "user",
        "assistant" => "assistant",
        "toolResult" | "tool" => "tool",
        other => other,
    };

    let ts_ms = message
        .get("timestamp")
        .and_then(Value::as_i64)
        .or_else(|| {
            record
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(jsrt::date::parse_date)
        })
        .unwrap_or(0);

    let max_chars = if role == "tool" { MAX_TOOL_CHARS } else { MAX_TEXT_CHARS };
    let text = extract_ultron_content(message.get("content")?, max_chars);
    if text.is_empty() {
        return None;
    }

    let mut meta = JsonMap::new();
    meta.insert("source".to_string(), Value::from("ultron"));
    if let Some(tool_name) = message.get("toolName").and_then(Value::as_str) {
        meta.insert("tool".to_string(), Value::from(tool_name));
    }

    Some(NewEvent {
        ts_ms,
        role: role.to_string(),
        kind: raw_role.to_string(),
        text,
        meta,
    })
}

fn extract_ultron_content(content: &Value, max_chars: usize) -> String {
    if let Some(text) = content.as_str() {
        return truncate_chars(text.trim(), max_chars);
    }

    let Some(blocks) = content.as_array() else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "text"
            && let Some(text) = block.get("text").and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            parts.push(text.trim().to_string());
        } else if kind == "toolCall"
            && let Some(name) = block.get("name").and_then(Value::as_str)
        {
            parts.push(format!("[toolCall:{name}]"));
        }
    }
    truncate_chars(&parts.join("\n"), max_chars)
}

fn import_memorantado(
    writer: &mut BulkWriter,
    addr: &str,
    stats: &mut ImportStats,
) -> Result<(), Box<dyn std::error::Error>> {
    let projects_val = http_get_json(addr, "/api/projects")?;
    let projects: Vec<String> = projects_val
        .get("projects")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();

    let now_ms = current_time_ms();
    for project in projects {
        let session_id = format!("memorantado-{}", sanitize_id(&project));
        if writer.has_session(&session_id)? {
            stats.skipped_existing += 1;
            continue;
        }

        let memories = fetch_memorantado_pages(addr, "/api/semantic-memories", &project)?;
        let episodes = fetch_memorantado_pages(addr, "/api/episodes", &project)?;
        if memories.is_empty() && episodes.is_empty() {
            continue;
        }

        let mut events = Vec::with_capacity(memories.len() + episodes.len());
        let mut cache_specs = Vec::new();

        for memory in &memories {
            let Some(event) = convert_semantic_memory(memory, &project) else {
                continue;
            };
            let event_idx = events.len() as u64;
            if let Some(cache_key) = hot_cache_key_for_memory(memory, &project) {
                cache_specs.push((cache_key, event.text.clone(), event_idx));
            }
            events.push(event);
        }

        for episode in &episodes {
            if let Some(event) = convert_episode(episode, &project) {
                events.push(event);
            }
        }

        let written = writer.append_batch(&session_id, events)?;
        writer.set_session_summary(
            &session_id,
            format!(
                "memorantado project {project} ({} memories, {} episodes)",
                memories.len(),
                episodes.len()
            ),
        )?;

        for (key, text, seq) in cache_specs {
            writer.cache_put(key, Value::from(text), vec![EventRef::new(&session_id, seq)], now_ms, None);
            stats.cache_entries += 1;
        }

        stats.memorantado_projects += 1;
        stats.memorantado_memories += memories.len();
        stats.memorantado_episodes += episodes.len();
        let _ = written;
    }

    Ok(())
}

fn fetch_memorantado_pages(
    addr: &str,
    endpoint: &str,
    project: &str,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let encoded_project = percent_encode(project);
    let mut all = Vec::new();
    let mut offset = 0usize;

    loop {
        let query = format!("project={encoded_project}&limit={MEMORANTADO_PAGE_SIZE}&offset={offset}");
        let path = format!("{endpoint}?{query}");
        let page = http_get_json(addr, &path)?;
        let Some(items) = page.as_array() else {
            break;
        };
        let count = items.len();
        all.extend(items.iter().cloned());
        if count < MEMORANTADO_PAGE_SIZE {
            break;
        }
        offset += count;
    }

    Ok(all)
}

fn convert_semantic_memory(memory: &Value, project: &str) -> Option<NewEvent> {
    let content = memory.get("content").and_then(Value::as_str)?.trim();
    if content.is_empty() {
        return None;
    }

    let ts_ms = memory
        .get("updatedAt")
        .or_else(|| memory.get("createdAt"))
        .and_then(Value::as_str)
        .and_then(jsrt::date::parse_date)
        .unwrap_or(0);
    let kind = memory.get("kind").and_then(Value::as_str).unwrap_or("semantic_memory");

    let mut meta = JsonMap::new();
    meta.insert("source".to_string(), Value::from("memorantado"));
    meta.insert("project".to_string(), Value::from(project));
    for field in ["id", "scope", "subject", "predicate", "object", "status", "key", "tags"] {
        if let Some(val) = memory.get(field)
            && !val.is_null()
        {
            meta.insert(field.to_string(), val.clone());
        }
    }

    Some(NewEvent {
        ts_ms,
        role: "memory".to_string(),
        kind: kind.to_string(),
        text: content.to_string(),
        meta,
    })
}

fn convert_episode(episode: &Value, project: &str) -> Option<NewEvent> {
    let content = episode.get("content").and_then(Value::as_str)?.trim();
    if content.is_empty() {
        return None;
    }

    let ts_ms = episode
        .get("createdAt")
        .and_then(Value::as_str)
        .and_then(jsrt::date::parse_date)
        .unwrap_or(0);
    let role = episode.get("role").and_then(Value::as_str).unwrap_or("episode");

    let mut meta = JsonMap::new();
    meta.insert("source".to_string(), Value::from("memorantado"));
    meta.insert("project".to_string(), Value::from(project));
    if let Some(id) = episode.get("id") {
        meta.insert("id".to_string(), id.clone());
    }
    if let Some(session) = episode.get("session").and_then(Value::as_str) {
        meta.insert("episode_session".to_string(), Value::from(session));
    }

    Some(NewEvent {
        ts_ms,
        role: role.to_string(),
        kind: "episode".to_string(),
        text: content.to_string(),
        meta,
    })
}

fn hot_cache_key_for_memory(memory: &Value, project: &str) -> Option<String> {
    let status = memory.get("status").and_then(Value::as_str).unwrap_or("");
    if status != "active" {
        return None;
    }
    if let Some(key) = memory.get("key").and_then(Value::as_str)
        && !key.trim().is_empty()
    {
        return Some(format!("{project}:{key}"));
    }
    let importance = memory.get("importance").and_then(Value::as_f64).unwrap_or(0.0);
    if importance >= 0.85
        && let Some(id) = memory.get("id").and_then(Value::as_u64)
    {
        return Some(format!("{project}:memory-{id}"));
    }
    None
}

fn http_get_json(addr: &str, path: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(addr)?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;

    let req = format!("GET {path} HTTP/1.0\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes())?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("malformed HTTP response from memorantando")?;
    let body = &raw[split + 4..];
    let text = std::str::from_utf8(body)?;
    Ok(parse(text)?)
}

fn percent_encode(input: &str) -> String {
    let mut encoded = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn sanitize_id(raw: &str) -> String {
    let mut out: String = raw
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("unnamed");
    }
    out
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| i64::try_from(dur.as_millis()).unwrap_or(i64::MAX))
}
