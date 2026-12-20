//! Host-side snapshot authentication and kernel snapshot/restore reports.
//!
//! The HMAC signing key lives only in the host so model-written Python cannot forge snapshots.
//! Signed format: one JSON signature line followed by `\n` and the exact kernel content bytes.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::OnceLock;

use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::{CellError, ExecutionResult, Status};

pub const SNAPSHOT_KEY_FILE: &str = "rlm-snapshot.key";
const SIGNATURE_FORMAT: &str = "ultron-rlm-snapshot-signature";
pub(crate) const KEY_BYTES: usize = 32;
pub const SNAPSHOT_ERROR_NAME: &str = "SnapshotIntegrityError";
/// Default cap on a single signed snapshot file (50 MiB). Override with `ULTRON_MAX_SNAPSHOT_BYTES`.
pub const DEFAULT_MAX_SNAPSHOT_BYTES: u64 = 50 * 1024 * 1024;
pub const ENV_MAX_SNAPSHOT_BYTES: &str = "ULTRON_MAX_SNAPSHOT_BYTES";

/// Maximum snapshot size in bytes (`0` disables the cap).
pub fn max_snapshot_bytes() -> u64 {
    std::env::var(ENV_MAX_SNAPSHOT_BYTES)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MAX_SNAPSHOT_BYTES)
}

/// Returns whether `name` is a temporary file left behind by an interrupted snapshot write.
pub fn is_orphan_snapshot_temp(name: &str) -> bool {
    name.starts_with('.') && (name.ends_with(".unsigned") || name.ends_with(".tmp"))
}

fn collect_sweep_dirs(root: &Path) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                dirs.push(entry.path());
            }
        }
    }
    dirs
}

fn try_remove_orphan_entry(
    entry: &std::fs::DirEntry,
    cutoff: Option<std::time::SystemTime>,
) -> Option<u64> {
    let name = entry.file_name();
    let name = name.to_str()?;
    if !is_orphan_snapshot_temp(name) {
        return None;
    }
    let meta = entry.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    if let (Some(cutoff), Ok(modified)) = (cutoff, meta.modified())
        && modified > cutoff
    {
        return None;
    }
    std::fs::remove_file(entry.path()).ok()?;
    Some(meta.len())
}

/// Removes orphaned `.unsigned` / `.tmp` snapshot files under `root` and its immediate
/// subdirectories older than `min_age`. Returns `(removed_files, freed_bytes)`.
pub fn sweep_orphan_snapshots(root: &Path, min_age: std::time::Duration) -> (usize, u64) {
    let cutoff = std::time::SystemTime::now().checked_sub(min_age);
    let mut removed = 0usize;
    let mut freed = 0u64;
    for dir in collect_sweep_dirs(root) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Some(bytes) = try_remove_orphan_entry(&entry, cutoff) {
                removed += 1;
                freed = freed.saturating_add(bytes);
            }
        }
    }
    (removed, freed)
}

/// Refused snapshot error reported back to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotAuthError(pub String);

impl std::fmt::Display for SnapshotAuthError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for SnapshotAuthError {}

fn hex64(text: &str) -> Option<Vec<u8>> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect()
}

/// Prepends an HMAC-SHA256 signature line over `content`.
pub fn sign_snapshot(key: &[u8], content: &[u8]) -> Vec<u8> {
    let mut line = JsonMap::new();
    line.insert("format".into(), JsonValue::from(SIGNATURE_FORMAT));
    line.insert("version".into(), JsonValue::from(1));
    line.insert("alg".into(), JsonValue::from("HMAC-SHA256"));
    line.insert(
        "hmac".into(),
        JsonValue::from(jsrt::hash::hex(&jsrt::hash::hmac_sha256(key, content))),
    );
    let mut signed = ultron_json::stringify_exact(&JsonValue::Object(line)).into_bytes();
    signed.push(b'\n');
    signed.extend_from_slice(content);
    signed
}

/// Verifies a signed snapshot and returns the sha256 hex of its content.
pub fn verify_snapshot(key: &[u8], raw: &[u8]) -> Result<String, SnapshotAuthError> {
    let newline = raw.iter().position(|&byte| byte == b'\n');
    let signature = newline
        .and_then(|pos| ultron_json::parse(&String::from_utf8_lossy(&raw[..pos])).ok())
        .filter(JsonValue::is_object);
    let is_sig = |rec: &JsonValue| {
        rec.get("format").and_then(JsonValue::as_str) == Some(SIGNATURE_FORMAT)
    };
    let Some(record) = signature.filter(is_sig) else {
        return Err(SnapshotAuthError(
            "snapshot integrity check failed: missing host signature (unsigned snapshots, \
             including ones written before snapshots were signed, are refused)"
                .into(),
        ));
    };
    let valid_header = record.get("version").and_then(JsonValue::as_f64) == Some(1.0)
        && record.get("alg").and_then(JsonValue::as_str) == Some("HMAC-SHA256");
    let Some(sig_hex) = record
        .get("hmac")
        .and_then(JsonValue::as_str)
        .filter(|_| valid_header)
    else {
        return Err(SnapshotAuthError(
            "snapshot integrity check failed: unsupported host signature".into(),
        ));
    };

    let content = &raw[newline.map_or(raw.len(), |pos| pos + 1)..];
    let expected = jsrt::hash::hmac_sha256(key, content);
    let actual = hex64(sig_hex).unwrap_or_default();
    let differs = actual.len() != expected.len()
        || actual
            .iter()
            .zip(expected.iter())
            .fold(0u8, |acc, (left, right)| acc | (left ^ right))
            != 0;
    if differs {
        return Err(SnapshotAuthError(
            "snapshot integrity check failed: HMAC signature mismatch (the snapshot was \
             modified or signed with another profile's key)"
                .into(),
        ));
    }
    Ok(jsrt::hash::sha256_hex(content))
}

pub(crate) fn parse_key(text: &str, path: &str) -> Result<Vec<u8>, String> {
    hex64(jsrt::string::trim(text)).ok_or_else(|| {
        format!(
            "RLM snapshot key {path} is malformed; delete it to create a new key \
             (existing snapshots become unrestorable)"
        )
    })
}

/// Reads `<agent_dir>/rlm-snapshot.key`, creating it with mode 0600 when absent.
pub fn load_or_create_snapshot_key(agent_dir: &Path) -> Result<Vec<u8>, String> {
    let path = agent_dir.join(SNAPSHOT_KEY_FILE);
    let shown = path.display().to_string();
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(mut file) => {
            let mut key = [0u8; KEY_BYTES];
            ultron_hash::fill_random(&mut key);
            file.write_all(format!("{}\n", jsrt::hash::hex(&key)).as_bytes())
                .map_err(|error| error.to_string())?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.to_string()),
    }
    let mode = std::fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        let perms = std::fs::Permissions::from_mode(0o600);
        std::fs::set_permissions(&path, perms).map_err(|error| error.to_string())?;
    }
    let contents = std::fs::read_to_string(&path).map_err(|error| error.to_string())?;
    parse_key(&contents, &shown)
}

/// Process-lifetime fallback signing key when no profile key is configured.
pub fn process_snapshot_key() -> Vec<u8> {
    static KEY: OnceLock<[u8; KEY_BYTES]> = OnceLock::new();
    KEY.get_or_init(|| {
        let mut key = [0u8; KEY_BYTES];
        ultron_hash::fill_random(&mut key);
        key
    })
    .to_vec()
}

/// Report of names saved and skipped in a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotReport {
    pub saved: Vec<String>,
    pub skipped: Vec<String>,
    pub reasons: JsonMap,
    pub sha256: String,
    pub content_sha256: Option<String>,
}

impl Eq for SnapshotReport {}

impl JsonEncode for SnapshotReport {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("saved".into(), self.saved.to_json());
        map.insert("skipped".into(), self.skipped.to_json());
        map.insert("reasons".into(), JsonValue::Object(self.reasons.clone()));
        map.insert("sha256".into(), JsonValue::from(self.sha256.clone()));
        if let Some(sha) = &self.content_sha256 {
            map.insert("contentSha256".into(), JsonValue::from(sha.clone()));
        }
        JsonValue::Object(map)
    }
}

/// Report of names restored and skipped from a snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct RestoreReport {
    pub restored: Vec<String>,
    pub missing: bool,
    pub skipped: Vec<String>,
    pub reasons: JsonMap,
}

impl Eq for RestoreReport {}

impl JsonEncode for RestoreReport {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("restored".into(), self.restored.to_json());
        map.insert("missing".into(), JsonValue::from(self.missing));
        map.insert("skipped".into(), self.skipped.to_json());
        map.insert("reasons".into(), JsonValue::Object(self.reasons.clone()));
        JsonValue::Object(map)
    }
}

impl SnapshotReport {
    pub fn reason(&self, name: &str) -> Option<&str> {
        self.reasons.get(name).and_then(JsonValue::as_str)
    }
}

impl RestoreReport {
    pub fn reason(&self, name: &str) -> Option<&str> {
        self.reasons.get(name).and_then(JsonValue::as_str)
    }
}

fn string_list(value: Option<&JsonValue>) -> Vec<String> {
    value
        .and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(String::from))
                .collect()
        })
}

fn string_record(value: Option<&JsonValue>) -> JsonMap {
    value
        .and_then(JsonValue::as_object)
        .map_or_else(JsonMap::new, |record| {
            record
                .iter()
                .filter(|(_, item)| item.is_string())
                .map(|(key, item)| (key.clone(), item.clone()))
                .collect()
        })
}

pub(crate) fn snapshot_report(value: Option<&JsonValue>) -> Option<SnapshotReport> {
    let report = value.filter(|value| value.is_object())?;
    Some(SnapshotReport {
        saved: string_list(report.get("saved")),
        skipped: string_list(report.get("skipped")),
        reasons: string_record(report.get("reasons")),
        sha256: report
            .get("sha256")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string(),
        content_sha256: report
            .get("content_sha256")
            .and_then(JsonValue::as_str)
            .map(String::from),
    })
}

pub(crate) fn restore_report(value: Option<&JsonValue>) -> Option<RestoreReport> {
    let report = value.filter(|value| value.is_object())?;
    Some(RestoreReport {
        restored: string_list(report.get("restored")),
        missing: report.get("missing").and_then(JsonValue::as_bool) == Some(true),
        skipped: string_list(report.get("skipped")),
        reasons: string_record(report.get("reasons")),
    })
}

pub(crate) fn snapshot_error(message: impl Into<String>) -> ExecutionResult {
    ExecutionResult {
        status: Status::Error,
        stdout: String::new(),
        stderr: String::new(),
        result: None,
        error: Some(CellError {
            ename: SNAPSHOT_ERROR_NAME.into(),
            evalue: message.into(),
            traceback: Vec::new(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sweep_orphan_removes_only_temps() {
        let base = std::env::temp_dir().join(format!(
            "kernel-sweep-test-{}",
            jsrt::random::random_hex(8)
        ));
        let sub = base.join("sess-1");
        std::fs::create_dir_all(&sub).unwrap();
        let orphan_u = sub.join(".main.snapshot.123.unsigned");
        let orphan_t = base.join(".lane.tmp");
        let real = sub.join("main.snapshot");
        std::fs::write(&orphan_u, b"1234").unwrap();
        std::fs::write(&orphan_t, b"56").unwrap();
        std::fs::write(&real, b"keep-me").unwrap();

        let (removed, freed) = sweep_orphan_snapshots(&base, std::time::Duration::ZERO);
        assert_eq!((removed, freed), (2, 6));
        assert!(!orphan_u.exists());
        assert!(!orphan_t.exists());
        assert!(real.exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
