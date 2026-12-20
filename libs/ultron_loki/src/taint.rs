//! Coarse-grained session taint tracking and monotonic privilege confinement.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use ultron_json::{JsonMap, JsonValue};

const TAINT_TTL_SECS: u64 = 60 * 60;
const TAINT_FILE: &str = "loki-session-taint.json";

const SECRET_PATH_MARKERS: [&str; 12] = [
    ".env",
    "id_rsa",
    "id_ed25519",
    ".pem",
    ".key",
    ".p12",
    "credentials",
    "secrets",
    ".aws/",
    ".ssh/",
    ".netrc",
    "token.json",
];

const OUTBOUND_SHELL_BINS: [&str; 8] = ["curl", "wget", "nc", "ncat", "ssh", "scp", "rsync", "gh"];
const INLINE_NET_MARKERS: [&str; 6] = [
    "urllib",
    "requests.post",
    "httpx.",
    "fetch(",
    "http.Post",
    "git push",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PrivilegeTier {
    ReadOnly = 0,
    ReadAndLocalWrite = 1,
    Full = 2,
}

impl PrivilegeTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::ReadAndLocalWrite => "local-write",
            Self::Full => "full",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw {
            "read-only" => Self::ReadOnly,
            "local-write" => Self::ReadAndLocalWrite,
            _ => Self::Full,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTaint {
    pub confidential: bool,
    pub untrusted: bool,
    pub privilege: PrivilegeTier,
    pub confidential_sources: Vec<String>,
    pub untrusted_sources: Vec<String>,
    pub updated_at: u64,
}

impl Default for SessionTaint {
    fn default() -> Self {
        Self {
            confidential: false,
            untrusted: false,
            privilege: PrivilegeTier::Full,
            confidential_sources: Vec::new(),
            untrusted_sources: Vec::new(),
            updated_at: now_unix_secs(),
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs())
}

fn taint_path(state_dir: &Path) -> PathBuf {
    state_dir.join(TAINT_FILE)
}

pub fn is_confidential_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    SECRET_PATH_MARKERS.iter().any(|marker| lower.contains(marker))
}

pub fn is_outbound_shell_command(command: &str) -> bool {
    if INLINE_NET_MARKERS.iter().any(|marker| command.contains(marker)) {
        return true;
    }

    for segment in command.split(['|', ';', '&', '\n']) {
        for word in segment.split_whitespace() {
            if (word.contains('=') && !word.starts_with('-'))
                || matches!(word, "env" | "sudo" | "nohup" | "timeout")
            {
                continue;
            }
            let bin = word.rsplit('/').next().unwrap_or(word);
            if OUTBOUND_SHELL_BINS.contains(&bin) {
                return true;
            }
            break;
        }
    }

    false
}

fn string_vec(obj: &JsonMap, key: &str) -> Vec<String> {
    obj.get(key)
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn load_map(state_dir: &Path) -> JsonMap {
    let Ok(raw) = std::fs::read_to_string(taint_path(state_dir)) else {
        return JsonMap::new();
    };
    ultron_json::parse(&raw)
        .ok()
        .and_then(|val| match val {
            JsonValue::Object(map) => Some(map),
            _ => None,
        })
        .unwrap_or_default()
}

fn save_map(state_dir: &Path, map: &JsonMap) -> std::io::Result<()> {
    std::fs::create_dir_all(state_dir)?;
    let path = taint_path(state_dir);
    let tmp = state_dir.join(format!("{TAINT_FILE}.tmp"));
    let body = ultron_json::stringify_pretty(&JsonValue::Object(map.clone()));
    std::fs::write(&tmp, body.as_bytes())?;
    std::fs::rename(&tmp, &path)
}

pub fn load_session(state_dir: &Path, session_id: &str) -> SessionTaint {
    let map = load_map(state_dir);
    let Some(JsonValue::Object(obj)) = map.get(session_id) else {
        return SessionTaint::default();
    };

    let updated_at = obj.get("updated_at").and_then(JsonValue::as_u64).unwrap_or(0);
    if now_unix_secs().saturating_sub(updated_at) > TAINT_TTL_SECS {
        return SessionTaint::default();
    }

    SessionTaint {
        confidential: obj
            .get("confidential")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        untrusted: obj
            .get("untrusted")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        privilege: PrivilegeTier::parse(
            obj.get("privilege")
                .and_then(JsonValue::as_str)
                .unwrap_or("full"),
        ),
        confidential_sources: string_vec(obj, "confidential_sources"),
        untrusted_sources: string_vec(obj, "untrusted_sources"),
        updated_at,
    }
}

fn save_session(state_dir: &Path, session_id: &str, state: &SessionTaint) -> std::io::Result<()> {
    let mut map = load_map(state_dir);
    let now = now_unix_secs();

    let expired: Vec<String> = map
        .iter()
        .filter(|(_, val)| {
            val.get("updated_at")
                .and_then(JsonValue::as_u64)
                .is_none_or(|ts| now.saturating_sub(ts) > TAINT_TTL_SECS)
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in expired {
        map.remove(&key);
    }

    let mut entry = JsonMap::new();
    entry.insert("confidential".into(), JsonValue::Bool(state.confidential));
    entry.insert("untrusted".into(), JsonValue::Bool(state.untrusted));
    entry.insert("privilege".into(), JsonValue::from(state.privilege.as_str()));
    entry.insert(
        "confidential_sources".into(),
        JsonValue::Array(state.confidential_sources.iter().cloned().map(JsonValue::from).collect()),
    );
    entry.insert(
        "untrusted_sources".into(),
        JsonValue::Array(state.untrusted_sources.iter().cloned().map(JsonValue::from).collect()),
    );
    entry.insert("updated_at".into(), JsonValue::from(now));

    map.insert(session_id.to_string(), JsonValue::Object(entry));
    save_map(state_dir, &map)
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if list.len() < 16 && !list.iter().any(|existing| existing == item) {
        list.push(item.to_string());
    }
}

pub fn record_read(state_dir: &Path, session_id: &str, path: &str) -> SessionTaint {
    let mut state = load_session(state_dir, session_id);
    if is_confidential_path(path) {
        state.confidential = true;
        push_unique(&mut state.confidential_sources, path);
        let _ = save_session(state_dir, session_id, &state);
    }
    state
}

pub fn record_untrusted(state_dir: &Path, session_id: &str, source: &str) -> SessionTaint {
    let mut state = load_session(state_dir, session_id);
    state.untrusted = true;
    push_unique(&mut state.untrusted_sources, source);
    let _ = save_session(state_dir, session_id, &state);
    state
}

pub fn narrow_privilege(
    state_dir: &Path,
    session_id: &str,
    requested: PrivilegeTier,
) -> SessionTaint {
    let mut state = load_session(state_dir, session_id);
    if requested < state.privilege {
        state.privilege = requested;
        let _ = save_session(state_dir, session_id, &state);
    }
    state
}

pub fn check_sink(
    state_dir: &Path,
    session_id: &str,
    sink_name: &str,
    required_tier: PrivilegeTier,
) -> Option<String> {
    let state = load_session(state_dir, session_id);
    if state.privilege < required_tier {
        let required = required_tier.as_str();
        let current = state.privilege.as_str();
        return Some(format!(
            "loki/privilege-violation: sink `{sink_name}` requires `{required}` privilege, \
             but session `{session_id}` is confined to `{current}`"
        ));
    }

    if required_tier == PrivilegeTier::Full && state.confidential && state.untrusted {
        let conf = state.confidential_sources.join(", ");
        let untr = state.untrusted_sources.join(", ");
        return Some(format!(
            "loki/taint-exfiltration: blocked outbound sink `{sink_name}` after \
             CONFIDENTIAL ({conf}) and UNTRUSTED ({untr}) reads"
        ));
    }

    None
}

pub fn check_any_active_session_sink(
    state_dir: &Path,
    session_id: &str,
    sink_name: &str,
    required_tier: PrivilegeTier,
) -> Option<String> {
    if let Some(hit) = check_sink(state_dir, session_id, sink_name, required_tier) {
        return Some(hit);
    }
    if session_id != "default" {
        return None;
    }

    let map = load_map(state_dir);
    for (key, _) in map.iter() {
        if key != "default"
            && let Some(hit) = check_sink(state_dir, key, sink_name, required_tier)
        {
            return Some(hit);
        }
    }

    None
}
