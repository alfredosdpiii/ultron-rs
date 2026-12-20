//! Multi-agent `flock`-backed TTL file leases and repository capability detection.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use ultron_json::{JsonMap, JsonValue};

const LEASES_REL_PATH: &str = ".loki/leases.json";
const LEASES_LOCK_REL_PATH: &str = ".loki/leases.lock";
pub const DEFAULT_LEASE_TTL_SECS: u64 = 30 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseEntry {
    pub path: String,
    pub session_id: String,
    pub expires_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoCapabilities {
    pub has_jujutsu: bool,
    pub has_mergiraf: bool,
    pub formal_triggers: Vec<String>,
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| dur.as_secs())
}

fn normalize_rel(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

fn read_leases_locked(path: &Path) -> JsonMap {
    let Ok(raw) = std::fs::read_to_string(path) else {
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

fn write_leases_atomic(path: &Path, map: &JsonMap) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let body = ultron_json::stringify_pretty(&JsonValue::Object(map.clone()));
    std::fs::write(&tmp, body.as_bytes())?;
    std::fs::rename(&tmp, path)
}

fn prune_expired(map: &mut JsonMap, now: u64) {
    let expired: Vec<String> = map
        .iter()
        .filter(|(_, val)| {
            val.get("expires_at")
                .and_then(JsonValue::as_u64)
                .is_none_or(|exp| exp <= now)
        })
        .map(|(key, _)| key.clone())
        .collect();

    for key in expired {
        map.remove(&key);
    }
}

fn acquire_lease_lock(root: &Path) -> Result<std::fs::File, String> {
    let lock_path = root.join(LEASES_LOCK_REL_PATH);
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("failed creating .loki dir: {err}"))?;
    }

    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|err| format!("failed opening lease lockfile: {err}"))?;

    file.lock()
        .map_err(|err| format!("failed locking leases.lock: {err}"))?;
    Ok(file)
}

pub fn claim_paths(
    root: &Path,
    session_id: &str,
    paths: &[String],
    ttl_secs: u64,
) -> Result<Vec<LeaseEntry>, String> {
    let _guard = acquire_lease_lock(root)?;
    let lease_file = root.join(LEASES_REL_PATH);
    let now = now_unix_secs();
    let mut map = read_leases_locked(&lease_file);
    prune_expired(&mut map, now);

    for raw in paths {
        let key = normalize_rel(raw);
        let Some(existing) = map.get(&key) else {
            continue;
        };
        let owner = existing
            .get("session_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        if !owner.is_empty() && owner != session_id {
            return Err(format!(
                "{key}:1: loki/lease-conflict: file is currently leased by session `{owner}`"
            ));
        }
    }

    let expires_at = now.saturating_add(ttl_secs);
    let mut claimed = Vec::new();
    for raw in paths {
        let key = normalize_rel(raw);
        let mut entry = JsonMap::new();
        entry.insert("session_id".into(), JsonValue::from(session_id));
        entry.insert("expires_at".into(), JsonValue::from(expires_at));
        map.insert(key.clone(), JsonValue::Object(entry));
        claimed.push(LeaseEntry {
            path: key,
            session_id: session_id.to_string(),
            expires_at,
        });
    }

    write_leases_atomic(&lease_file, &map)
        .map_err(|err| format!("failed writing leases: {err}"))?;
    Ok(claimed)
}

pub fn release_paths(root: &Path, session_id: &str, paths: &[String]) -> Result<usize, String> {
    let _guard = acquire_lease_lock(root)?;
    let lease_file = root.join(LEASES_REL_PATH);
    let now = now_unix_secs();
    let mut map = read_leases_locked(&lease_file);
    prune_expired(&mut map, now);

    let filter_set: Vec<String> = paths.iter().map(|path| normalize_rel(path)).collect();
    let to_remove: Vec<String> = map
        .iter()
        .filter(|(key, val)| {
            let owner = val
                .get("session_id")
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            owner == session_id && (filter_set.is_empty() || filter_set.contains(key))
        })
        .map(|(key, _)| key.clone())
        .collect();

    let removed = to_remove.len();
    for key in to_remove {
        map.remove(&key);
    }

    write_leases_atomic(&lease_file, &map)
        .map_err(|err| format!("failed writing leases: {err}"))?;
    Ok(removed)
}

pub fn list_active_leases(root: &Path) -> Vec<LeaseEntry> {
    let now = now_unix_secs();
    let mut map = read_leases_locked(&root.join(LEASES_REL_PATH));
    prune_expired(&mut map, now);

    map.into_iter()
        .map(|(path, val)| LeaseEntry {
            path,
            session_id: val
                .get("session_id")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string(),
            expires_at: val.get("expires_at").and_then(JsonValue::as_u64).unwrap_or(0),
        })
        .collect()
}

pub fn check_lease_conflict(root: &Path, path: &str, session_id: &str) -> Option<String> {
    let key = normalize_rel(path);
    for lease in list_active_leases(root) {
        if lease.path == key && lease.session_id != session_id {
            return Some(format!(
                "{key}:1: loki/lease-conflict: file is leased by active session `{}` \
                 | Fix: avoid parallel edits to `{key}` or release the lease first.",
                lease.session_id
            ));
        }
    }
    None
}

fn find_files_with_suffix(root: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir_name in ["specs", "formal", "quint", "src", "migrations"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir_name)) else {
            continue;
        };
        for entry in entries.flatten().take(40) {
            let candidate = entry.path();
            if candidate.to_string_lossy().ends_with(suffix) {
                found.push(candidate);
            }
        }
    }
    found
}

pub fn detect_capabilities(root: &Path, changed_files: &[String]) -> RepoCapabilities {
    let has_jujutsu = root.join(".jj").is_dir();
    let has_mergiraf = crate::proc::which("mergiraf").is_some();
    let mut triggers = Vec::new();

    if !find_files_with_suffix(root, ".qnt").is_empty() {
        triggers.push("quint run --max-samples=1000".to_string());
    }

    let touched_migration = changed_files
        .iter()
        .any(|path| path.contains("migrations/") || path.ends_with(".sql"));
    if touched_migration && crate::proc::which("eugene").is_some() {
        triggers.push("eugene lint".to_string());
    }

    for rel in changed_files.iter().take(20) {
        if !rel.ends_with(".rs") {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(root.join(rel)) else {
            continue;
        };
        if src.contains("#[cfg(shuttle)]") && !triggers.iter().any(|item| item.contains("shuttle")) {
            triggers.push("cargo test --features shuttle".to_string());
        }
        if src.contains("#[kani::proof]") && !triggers.iter().any(|item| item.contains("kani")) {
            triggers.push("cargo kani".to_string());
        }
    }

    RepoCapabilities {
        has_jujutsu,
        has_mergiraf,
        formal_triggers: triggers,
    }
}
