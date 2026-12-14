//! Account-specific picker inventory from `agy models`. Explicit IDs do not require discovery.
use crate::models::antigravity_model;
use crate::types::Model;
use serde::{Deserialize, Serialize};
use signals::child::{self, Bound, Stop};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DISK_CACHE_VERSION: u32 = 1;
const DISK_CACHE_FILE: &str = "antigravity-models-v1.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    mtime_ns: u128,
    len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    cache_path: PathBuf,
    home: PathBuf,
    executable: PathBuf,
    executable_stamp: Option<FileStamp>,
    settings_stamp: Option<FileStamp>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedModel {
    id: String,
    name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DiskCache {
    version: u32,
    home: String,
    executable: String,
    executable_stamp: Option<FileStamp>,
    settings_stamp: Option<FileStamp>,
    expires_unix_ms: u64,
    models: Vec<CachedModel>,
}

struct Snapshot {
    key: CacheKey,
    expires: Instant,
    models: Vec<Model>,
}

const HOME_PREFIXES: &[&str] = &[".gemini/antigravity-cli/bin", ".local/bin", "bin"];
const SYSTEM_PREFIXES: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

/// Locate `agy` on `path`, falling back to its standard install directories under `home` and system prefixes
/// (a systemd service or desktop launch often inherits a bare PATH).
pub fn resolve_agy(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(found) = jsrt::process::which("agy", path) {
        return Some(found);
    }
    let prefixes: Vec<String> = home
        .filter(|h| h.is_absolute())
        .into_iter()
        .flat_map(|h| HOME_PREFIXES.iter().map(move |p| h.join(p).display().to_string()))
        .chain(SYSTEM_PREFIXES.iter().map(|p| (*p).to_string()))
        .collect();
    jsrt::process::which("agy", &prefixes.join(":"))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some(FileStamp {
        mtime_ns,
        len: meta.len(),
    })
}

fn cache_key(cache_dir: &Path, home: &Path, executable: PathBuf) -> CacheKey {
    let executable_stamp = file_stamp(&executable);
    let settings_stamp = file_stamp(&home.join(".gemini/antigravity-cli/settings.json"));
    CacheKey {
        cache_path: cache_dir.join(DISK_CACHE_FILE),
        home: home.into(),
        executable,
        executable_stamp,
        settings_stamp,
    }
}

fn rebuild_models(cached: &[CachedModel]) -> Vec<Model> {
    cached
        .iter()
        .filter_map(|entry| {
            let mut model = antigravity_model(&entry.id)?;
            if entry.name.trim().is_empty() {
                return None;
            }
            model.name = entry.name.clone();
            Some(model)
        })
        .collect()
}

fn read_disk_cache(key: &CacheKey, now_ms: u64) -> Option<(Vec<Model>, Duration)> {
    let raw = fs::read_to_string(&key.cache_path).ok()?;
    let entry: DiskCache = serde_json::from_str(&raw).ok()?;
    if entry.version != DISK_CACHE_VERSION
        || entry.home != key.home.to_string_lossy()
        || entry.executable != key.executable.to_string_lossy()
        || entry.executable_stamp != key.executable_stamp
        || entry.settings_stamp != key.settings_stamp
        || now_ms >= entry.expires_unix_ms
    {
        return None;
    }
    let remaining = Duration::from_millis(entry.expires_unix_ms - now_ms);
    Some((rebuild_models(&entry.models), remaining))
}

fn write_disk_cache(key: &CacheKey, ttl: Duration, models: &[Model]) {
    let Some(parent) = key.cache_path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let expires_unix_ms = now_unix_ms().saturating_add(u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX));
    let payload = DiskCache {
        version: DISK_CACHE_VERSION,
        home: key.home.to_string_lossy().into_owned(),
        executable: key.executable.to_string_lossy().into_owned(),
        executable_stamp: key.executable_stamp.clone(),
        settings_stamp: key.settings_stamp.clone(),
        expires_unix_ms,
        models: models
            .iter()
            .map(|m| CachedModel {
                id: m.id.clone(),
                name: m.name.clone(),
            })
            .collect(),
    };
    if let Ok(bytes) = serde_json::to_vec(&payload) {
        let _ = jsrt::fs::atomic_write(&key.cache_path, &bytes);
    }
}

fn run_agy_models(executable: &Path, path: &str, home: &Path) -> Vec<Model> {
    let mut command = Command::new(executable);
    command
        .arg("models")
        .env("PATH", path)
        .env("HOME", home)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let bound = Bound {
        timeout: Some(Duration::from_secs(4)),
        keep: Some(256 * 1024),
        stop: Stop {
            group: true,
            term_grace: None,
        },
    };
    child::run(&mut command, None, bound)
        .ok()
        .filter(|out| out.success() && !out.cut)
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map_or_default(|tsv| parse(&tsv))
}

pub fn discover(path: &str, home: &Path) -> Vec<Model> {
    discover_cached(path, home, &home.join(".ultron/agent/cache"))
}

pub fn discover_cached(path: &str, home: &Path, cache_dir: &Path) -> Vec<Model> {
    static CACHE: Mutex<Option<Snapshot>> = Mutex::new(None);
    let Some(executable) = resolve_agy(path, Some(home)) else {
        return vec![];
    };
    let key = cache_key(cache_dir, home, executable);
    let mut cache = jsrt::sync::lock(&CACHE);
    if let Some(hit) = cache
        .as_ref()
        .filter(|hit| hit.key == key && Instant::now() < hit.expires)
    {
        return hit.models.clone();
    }
    if let Some((models, remaining)) = read_disk_cache(&key, now_unix_ms()) {
        *cache = Some(Snapshot {
            key,
            expires: Instant::now() + remaining,
            models: models.clone(),
        });
        return models;
    }
    let models = run_agy_models(&key.executable, path, home);
    let ttl = Duration::from_secs(if models.is_empty() { 15 } else { 300 });
    write_disk_cache(&key, ttl, &models);
    *cache = Some(Snapshot {
        key,
        expires: Instant::now() + ttl,
        models: models.clone(),
    });
    models
}

fn parse(tsv: &str) -> Vec<Model> {
    let mut seen = std::collections::HashSet::new();
    tsv.lines()
        .filter_map(|line| {
            let (id, name) = line.trim().split_once('\t')?;
            let mut model = antigravity_model(id)?;
            if name.trim().is_empty() || !seen.insert(id) {
                return None;
            }
            model.name = name.trim().into();
            Some(model)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_fake_agy(dir: &Path, count_file: &Path, output: &str) -> PathBuf {
        let script = dir.join("agy");
        let body = format!(
            "#!/bin/sh\necho x >> '{}'\nprintf '%s' '{}'\n",
            count_file.display(),
            output
        );
        fs::write(&script, body).expect("write fake agy");
        let mut perms = fs::metadata(&script).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod");
        script
    }

    fn call_count(count_file: &Path) -> usize {
        fs::read_to_string(count_file).map_or(0, |s| s.lines().count())
    }

    #[test]
    fn antigravity_preserves_advertised_ids_and_labels_once() {
        let models = super::parse(
            "Fetching...\nfirst-id\tFriendly First\nfirst-id\tDuplicate\nbad id\tBad\nnew-id\tNew Model\n",
        );
        assert_eq!(
            models
                .iter()
                .map(|m| (m.id.as_str(), m.name.as_str()))
                .collect::<Vec<_>>(),
            [("first-id", "Friendly First"), ("new-id", "New Model")]
        );
    }

    #[test]
    fn disk_cache_hits_and_invalidates_on_corrupt_expired_or_binary_change() {
        let tmp = tempfile::tempdir_in(jsrt::fs::temp_dir()).expect("tempdir");
        let bin_dir = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let count_file = tmp.path().join("calls.txt");
        let agy = write_fake_agy(&bin_dir, &count_file, "model-a\tModel A\n");
        let path_env = bin_dir.display().to_string();

        let first = discover_cached(&path_env, &home, &cache_dir);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].id, "model-a");
        assert_eq!(call_count(&count_file), 1);

        let key = cache_key(&cache_dir, &home, agy.clone());
        let (disk_models, _) = read_disk_cache(&key, now_unix_ms()).expect("valid disk cache hit");
        assert_eq!(disk_models.len(), 1);
        assert_eq!(disk_models[0].name, "Model A");

        assert!(read_disk_cache(&key, u64::MAX).is_none());
        let other_key = cache_key(&cache_dir, &tmp.path().join("other-home"), agy);
        assert!(read_disk_cache(&other_key, now_unix_ms()).is_none());

        fs::write(&key.cache_path, "{corrupt json").unwrap();
        assert!(read_disk_cache(&key, now_unix_ms()).is_none());

        write_fake_agy(&bin_dir, &count_file, "model-b\tModel B Extra\n");
        let refreshed = discover_cached(&path_env, &home, &cache_dir);
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].id, "model-b");
        assert_eq!(call_count(&count_file), 2);
    }
}
