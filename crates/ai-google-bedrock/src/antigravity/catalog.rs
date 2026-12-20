//! Account-specific picker inventory from `agy models`. Explicit IDs do not require discovery.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ai_types::types::Model;
use signals::child::{self, Bound, Stop};
use ultron_json::{from_json_str, impl_json_struct, to_json_string};

use crate::provider::antigravity_model;

const DISK_CACHE_VERSION: u32 = 1;
const DISK_CACHE_FILE: &str = "antigravity-models-v1.json";
const AGY_MODELS_TIMEOUT: Duration = Duration::from_secs(15);
const CACHE_FRESH_TTL: Duration = Duration::from_secs(300);
const CACHE_RETRY_BACKOFF: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    mtime_ns: u64,
    len: u64,
}

impl_json_struct!(FileStamp {
    required mtime_ns: "mtime_ns",
    required len: "len",
});

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    cache_path: PathBuf,
    home: PathBuf,
    executable: PathBuf,
    executable_stamp: Option<FileStamp>,
    settings_stamp: Option<FileStamp>,
}

#[derive(Clone, Debug)]
struct CachedModel {
    id: String,
    name: String,
}

impl_json_struct!(CachedModel {
    required id: "id",
    required name: "name",
});

#[derive(Clone, Debug)]
struct DiskCache {
    version: u32,
    home: String,
    executable: String,
    executable_stamp: Option<FileStamp>,
    settings_stamp: Option<FileStamp>,
    expires_unix_ms: u64,
    models: Vec<CachedModel>,
}

impl_json_struct!(DiskCache {
    required version: "version",
    required home: "home",
    required executable: "executable",
    optional executable_stamp: "executable_stamp",
    optional settings_stamp: "settings_stamp",
    required expires_unix_ms: "expires_unix_ms",
    required models: "models",
});

struct Snapshot {
    key: CacheKey,
    expires: Instant,
    models: Vec<Model>,
}

const HOME_PREFIXES: &[&str] = &[".gemini/antigravity-cli/bin", ".local/bin", "bin"];
const SYSTEM_PREFIXES: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];

/// Locate `agy` on `path`, falling back to its standard install directories under `home` and
/// system prefixes (a systemd service or desktop launch often inherits a bare PATH).
pub fn resolve_agy(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(found) = jsrt::process::which("agy", path) {
        return Some(found);
    }
    let prefixes: Vec<String> = home
        .filter(|dir| dir.is_absolute())
        .into_iter()
        .flat_map(|dir| {
            HOME_PREFIXES
                .iter()
                .map(move |suffix| dir.join(suffix).display().to_string())
        })
        .chain(SYSTEM_PREFIXES.iter().map(|prefix| (*prefix).to_string()))
        .collect();
    jsrt::process::which("agy", &prefixes.join(":"))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| u64::try_from(dur.as_millis()).unwrap_or(u64::MAX))
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let nanos = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let mtime_ns = u64::try_from(nanos).unwrap_or(u64::MAX);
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

enum DiskCacheLookup {
    Fresh {
        models: Vec<Model>,
        remaining: Duration,
    },
    Stale {
        models: Vec<Model>,
    },
    Miss,
}

fn read_disk_cache(key: &CacheKey, now_ms: u64) -> DiskCacheLookup {
    let Ok(raw) = fs::read_to_string(&key.cache_path) else {
        return DiskCacheLookup::Miss;
    };
    let Ok(entry) = from_json_str::<DiskCache>(&raw) else {
        return DiskCacheLookup::Miss;
    };
    if entry.version != DISK_CACHE_VERSION
        || entry.home != key.home.to_string_lossy()
        || entry.executable != key.executable.to_string_lossy()
        || entry.executable_stamp != key.executable_stamp
        || entry.settings_stamp != key.settings_stamp
    {
        return DiskCacheLookup::Miss;
    }
    let models = rebuild_models(&entry.models);
    if models.is_empty() {
        return DiskCacheLookup::Miss;
    }
    if now_ms < entry.expires_unix_ms {
        DiskCacheLookup::Fresh {
            models,
            remaining: Duration::from_millis(entry.expires_unix_ms - now_ms),
        }
    } else {
        DiskCacheLookup::Stale { models }
    }
}

fn write_disk_cache(key: &CacheKey, now_ms: u64, ttl: Duration, models: &[Model]) {
    if models.is_empty() {
        return;
    }
    let Some(parent) = key.cache_path.parent() else {
        return;
    };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    let ttl_ms = u64::try_from(ttl.as_millis()).unwrap_or(u64::MAX);
    let expires_unix_ms = now_ms.saturating_add(ttl_ms);
    let payload = DiskCache {
        version: DISK_CACHE_VERSION,
        home: key.home.to_string_lossy().into_owned(),
        executable: key.executable.to_string_lossy().into_owned(),
        executable_stamp: key.executable_stamp.clone(),
        settings_stamp: key.settings_stamp.clone(),
        expires_unix_ms,
        models: models
            .iter()
            .map(|model| CachedModel {
                id: model.id.clone(),
                name: model.name.clone(),
            })
            .collect(),
    };
    let encoded = to_json_string(&payload);
    let _ = jsrt::fs::atomic_write(&key.cache_path, encoded.as_bytes());
}

fn run_agy_models_with_timeout(
    executable: &Path,
    path: &str,
    home: &Path,
    timeout: Duration,
) -> Vec<Model> {
    let mut command = Command::new(executable);
    command
        .arg("models")
        .env("PATH", path)
        .env("HOME", home)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let bound = Bound {
        timeout: Some(timeout),
        keep: Some(256 * 1024),
        stop: Stop {
            group: true,
            term_grace: None,
        },
    };
    child::run(&mut command, None, bound)
        .ok()
        .filter(|output| output.success() && !output.cut)
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or_else(Vec::new, |tsv| parse(&tsv))
}

fn run_agy_models(executable: &Path, path: &str, home: &Path) -> Vec<Model> {
    run_agy_models_with_timeout(executable, path, home, AGY_MODELS_TIMEOUT)
}

fn store_snapshot(
    cache: &mut Option<Snapshot>,
    key: CacheKey,
    expires: Instant,
    models: Vec<Model>,
) -> Vec<Model> {
    *cache = Some(Snapshot {
        key,
        expires,
        models: models.clone(),
    });
    models
}

fn discover_with_runner(
    cache: &mut Option<Snapshot>,
    key: CacheKey,
    now_instant: Instant,
    now_ms: u64,
    run: impl FnOnce() -> Vec<Model>,
) -> Vec<Model> {
    if let Some(hit) = cache
        .as_ref()
        .filter(|snap| snap.key == key && now_instant < snap.expires)
    {
        return hit.models.clone();
    }
    let fallback = match read_disk_cache(&key, now_ms) {
        DiskCacheLookup::Fresh { models, remaining } => {
            return store_snapshot(cache, key, now_instant + remaining, models);
        }
        DiskCacheLookup::Stale { models } => Some(models),
        DiskCacheLookup::Miss => cache
            .as_ref()
            .filter(|snap| snap.key == key && !snap.models.is_empty())
            .map(|snap| snap.models.clone()),
    };
    let fresh = run();
    if fresh.is_empty() {
        return store_snapshot(
            cache,
            key,
            now_instant + CACHE_RETRY_BACKOFF,
            fallback.unwrap_or_default(),
        );
    }
    write_disk_cache(&key, now_ms, CACHE_FRESH_TTL, &fresh);
    store_snapshot(cache, key, now_instant + CACHE_FRESH_TTL, fresh)
}

pub fn discover(path: &str, home: &Path) -> Vec<Model> {
    discover_cached(path, home, &home.join(".ultron/agent/cache"))
}

pub fn discover_cached(path: &str, home: &Path, cache_dir: &Path) -> Vec<Model> {
    static CACHE: Mutex<Option<Snapshot>> = Mutex::new(None);
    let Some(executable) = resolve_agy(path, Some(home)) else {
        return vec![];
    };
    let key = cache_key(cache_dir, home, executable.clone());
    let mut cache = jsrt::sync::lock(&CACHE);
    discover_with_runner(&mut cache, key, Instant::now(), now_unix_ms(), || {
        run_agy_models(&executable, path, home)
    })
}

fn parse(tsv: &str) -> Vec<Model> {
    let mut seen = HashSet::new();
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
    use crate::antigravity::client::TempDir;
    use std::os::unix::fs::PermissionsExt;

    fn tempdir() -> TempDir {
        TempDir::new_in(&jsrt::fs::temp_dir()).expect("tempdir")
    }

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
        fs::read_to_string(count_file).map_or(0, |text| text.lines().count())
    }

    #[test]
    fn parse_dedupes_ids_and_labels() {
        let models = super::parse(
            "Fetching...\nfirst-id\tFriendly First\nfirst-id\tDuplicate\n\
             bad id\tBad\nnew-id\tNew Model\n",
        );
        assert_eq!(
            models
                .iter()
                .map(|model| (model.id.as_str(), model.name.as_str()))
                .collect::<Vec<_>>(),
            [("first-id", "Friendly First"), ("new-id", "New Model")]
        );
    }

    #[test]
    fn disk_cache_hits_and_invalidates() {
        let tmp = tempdir();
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
        let DiskCacheLookup::Fresh {
            models: disk_models,
            ..
        } = read_disk_cache(&key, now_unix_ms())
        else {
            panic!("expected fresh disk cache hit");
        };
        assert_eq!(disk_models.len(), 1);
        assert_eq!(disk_models[0].name, "Model A");

        let DiskCacheLookup::Stale {
            models: stale_models,
        } = read_disk_cache(&key, u64::MAX)
        else {
            panic!("expected stale disk cache entry past expiry");
        };
        assert_eq!(stale_models.len(), 1);
        assert_eq!(stale_models[0].id, "model-a");

        let other_key = cache_key(&cache_dir, &tmp.path().join("other-home"), agy);
        assert!(matches!(
            read_disk_cache(&other_key, now_unix_ms()),
            DiskCacheLookup::Miss
        ));

        fs::write(&key.cache_path, "{corrupt json").unwrap();
        assert!(matches!(
            read_disk_cache(&key, now_unix_ms()),
            DiskCacheLookup::Miss
        ));

        write_fake_agy(&bin_dir, &count_file, "model-b\tModel B Extra\n");
        let refreshed = discover_cached(&path_env, &home, &cache_dir);
        assert_eq!(refreshed.len(), 1);
        assert_eq!(refreshed[0].id, "model-b");
        assert_eq!(call_count(&count_file), 2);
    }

    fn write_script(dir: &Path, body: &str) -> PathBuf {
        let script = dir.join("agy");
        fs::write(&script, body).expect("write fake agy");
        let mut perms = fs::metadata(&script).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).expect("chmod");
        script
    }

    fn write_raw_disk_cache(key: &CacheKey, expires_unix_ms: u64, models: Vec<CachedModel>) {
        if let Some(parent) = key.cache_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let payload = DiskCache {
            version: DISK_CACHE_VERSION,
            home: key.home.to_string_lossy().into_owned(),
            executable: key.executable.to_string_lossy().into_owned(),
            executable_stamp: key.executable_stamp.clone(),
            settings_stamp: key.settings_stamp.clone(),
            expires_unix_ms,
            models,
        };
        fs::write(&key.cache_path, to_json_string(&payload)).unwrap();
    }

    #[test]
    fn failing_agy_skips_empty_cache() {
        let tmp = tempdir();
        let bin_dir = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        write_script(&bin_dir, "#!/bin/sh\nexit 1\n");

        let empty = discover_cached(&bin_dir.display().to_string(), &home, &cache_dir);
        assert!(empty.is_empty(), "failing agy returns no models");
        assert!(
            !cache_dir.join(DISK_CACHE_FILE).exists(),
            "failing agy must not write an empty disk cache file"
        );

        let bin_dir2 = tmp.path().join("bin2");
        let home2 = tmp.path().join("home2");
        let cache_dir2 = tmp.path().join("cache2");
        fs::create_dir_all(&bin_dir2).unwrap();
        fs::create_dir_all(&home2).unwrap();
        let agy2 = write_script(
            &bin_dir2,
            "#!/bin/sh\nprintf 'recovered-model\tRecovered Model\n'\n",
        );
        let key2 = cache_key(&cache_dir2, &home2, agy2);
        write_raw_disk_cache(&key2, now_unix_ms().saturating_add(300_000), vec![]);

        let recovered = discover_cached(&bin_dir2.display().to_string(), &home2, &cache_dir2);
        assert_eq!(
            recovered
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["recovered-model"],
            "pre-existing empty disk cache must be ignored"
        );
    }

    #[test]
    fn expired_cache_serves_stale_on_error() {
        let tmp = tempdir();
        let bin_dir = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        let agy = write_script(&bin_dir, "#!/bin/sh\nexit 1\n");
        let key = cache_key(&cache_dir, &home, agy);
        write_raw_disk_cache(
            &key,
            1,
            vec![CachedModel {
                id: "good-model".into(),
                name: "Good Model".into(),
            }],
        );

        let models = discover_cached(&bin_dir.display().to_string(), &home, &cache_dir);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["good-model"],
            "expired disk cache should still serve last-known-good models on agy failure"
        );

        let on_disk: DiskCache =
            from_json_str(&fs::read_to_string(&key.cache_path).unwrap()).unwrap();
        assert_eq!(
            on_disk
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["good-model"],
            "failed refresh must not clobber valid disk cache models"
        );
    }

    #[test]
    fn slow_agy_models_completes() {
        let tmp = tempdir();
        let bin_dir = tmp.path().join("bin");
        let home = tmp.path().join("home");
        let cache_dir = tmp.path().join("cache");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&home).unwrap();
        write_script(
            &bin_dir,
            "#!/bin/sh\nsleep 4.2\nprintf 'slow-model\tSlow Model\n'\n",
        );
        let path_env = format!("{}:/usr/bin:/bin", bin_dir.display());

        let models = discover_cached(&path_env, &home, &cache_dir);
        assert_eq!(
            models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            ["slow-model"],
            "agy models taking >4s must not be killed prematurely"
        );
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut state = self.0;
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            self.0 = state;
            state
        }
    }

    struct PropModel {
        cache_path: PathBuf,
        home: PathBuf,
        executable: PathBuf,
        exec_gen: u64,
        settings_gen: u64,
        now_instant: Instant,
        now_ms: u64,
        mem: Option<Snapshot>,
        expected_disk: Option<(u64, u64, Vec<String>, u64)>,
    }

    impl PropModel {
        fn new(dir: &Path) -> Self {
            Self {
                cache_path: dir.join(DISK_CACHE_FILE),
                home: dir.join("home"),
                executable: dir.join("bin/agy"),
                exec_gen: 1,
                settings_gen: 1,
                now_instant: Instant::now(),
                now_ms: 1_700_000_000_000,
                mem: None,
                expected_disk: None,
            }
        }

        fn key(&self) -> CacheKey {
            CacheKey {
                cache_path: self.cache_path.clone(),
                home: self.home.clone(),
                executable: self.executable.clone(),
                executable_stamp: Some(FileStamp {
                    mtime_ns: self.exec_gen,
                    len: self.exec_gen,
                }),
                settings_stamp: Some(FileStamp {
                    mtime_ns: self.settings_gen,
                    len: self.settings_gen,
                }),
            }
        }

        fn advance(&mut self, secs: u64) {
            self.now_instant += Duration::from_secs(secs);
            self.now_ms += secs * 1_000;
        }

        fn verify_runner_outcome(
            &mut self,
            tag: &str,
            cand_ids: Vec<String>,
            out_ids: &[String],
            fallback: Vec<String>,
            disk_before: Option<Vec<u8>>,
        ) {
            if cand_ids.is_empty() {
                assert_eq!(out_ids, fallback.as_slice(), "{tag}: failed refresh fallback");
                let disk_after = fs::read(&self.cache_path).ok();
                assert_eq!(disk_after, disk_before, "{tag}: failed refresh touched disk");
                return;
            }
            assert_eq!(out_ids, cand_ids.as_slice(), "{tag}: runner output mismatch");
            let new_exp = self.now_ms + 300_000;
            self.expected_disk = Some((self.exec_gen, self.settings_gen, cand_ids, new_exp));
            let raw = fs::read_to_string(&self.cache_path).unwrap();
            let on_disk: DiskCache = from_json_str(&raw).unwrap();
            assert!(!on_disk.models.is_empty(), "{tag}: disk cache empty");
        }

        fn run_discover(&mut self, seed: u64, step: usize, candidate: Vec<Model>) {
            let tag = format!("seed={seed} step={step}");
            let key = self.key();
            let mem_fresh = self
                .mem
                .as_ref()
                .filter(|snap| snap.key == key && self.now_instant < snap.expires)
                .map(|snap| ids(&snap.models));
            let mem_stale = self
                .mem
                .as_ref()
                .filter(|snap| snap.key == key && !snap.models.is_empty())
                .map(|snap| ids(&snap.models));
            let disk_for_key = self
                .expected_disk
                .as_ref()
                .filter(|(exec_gen, settings_gen, _, _)| {
                    *exec_gen == self.exec_gen && *settings_gen == self.settings_gen
                })
                .map(|(_, _, models, exp)| (models.clone(), *exp));
            let disk_before = fs::read(&self.cache_path).ok();

            let mut called = false;
            let cand_ids = ids(&candidate);
            let out =
                discover_with_runner(&mut self.mem, key, self.now_instant, self.now_ms, || {
                    called = true;
                    candidate
                });
            let out_ids = ids(&out);

            if let Some(expected) = mem_fresh {
                assert!(!called, "{tag}: fresh memory hit called runner");
                assert_eq!(out_ids, expected, "{tag}: fresh memory models mismatch");
                return;
            }
            if let Some((disk_models, _)) = disk_for_key
                .as_ref()
                .filter(|(_, exp)| self.now_ms < *exp)
            {
                assert!(!called, "{tag}: fresh disk hit called runner");
                assert_eq!(out_ids, *disk_models, "{tag}: fresh disk models mismatch");
                return;
            }
            assert!(called, "{tag}: cache miss/expired must invoke runner");

            let fallback = disk_for_key
                .map(|(models, _)| models)
                .or(mem_stale)
                .unwrap_or_default();
            self.verify_runner_outcome(&tag, cand_ids, &out_ids, fallback, disk_before);
        }

        fn advance_random(&mut self, rng: &mut Rng) {
            let secs = match rng.next() % 3 {
                0 => (rng.next() % 10) + 1,
                1 => (rng.next() % 45) + 16,
                _ => (rng.next() % 300) + 301,
            };
            self.advance(secs);
        }

        fn corrupt_disk_cache(&mut self, rng: &mut Rng) {
            if rng.next() % 2 == 0 {
                fs::write(&self.cache_path, "{corrupt json").unwrap();
            } else {
                write_raw_disk_cache(&self.key(), self.now_ms + 300_000, vec![]);
            }
            self.expected_disk = None;
        }

        fn apply_op(&mut self, seed: u64, step: usize, rng: &mut Rng) {
            match rng.next() % 10 {
                0..=2 => self.advance_random(rng),
                3..=4 => self.run_discover(seed, step, sample_models(rng.next())),
                5..=6 => self.run_discover(seed, step, vec![]),
                7 => self.mem = None,
                8 => self.corrupt_disk_cache(rng),
                _ if rng.next() % 2 == 0 => self.exec_gen += 1,
                _ => self.settings_gen += 1,
            }
        }
    }

    fn ids(models: &[Model]) -> Vec<String> {
        models.iter().map(|model| model.id.clone()).collect()
    }

    fn sample_models(variant: u64) -> Vec<Model> {
        match variant % 3 {
            0 => parse("alpha\tAlpha\n"),
            1 => parse("beta\tBeta\ngamma\tGamma\n"),
            _ => parse("delta\tDelta\nepsilon\tEpsilon\n"),
        }
    }

    #[test]
    fn catalog_cache_state_machine() {
        let mut total_ops = 0usize;
        for seed in 1..=50u64 {
            let tmp = tempdir();
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut state = PropModel::new(tmp.path());
            for step in 0..250usize {
                total_ops += 1;
                state.apply_op(seed, step, &mut rng);
            }
        }
        assert_eq!(total_ops, 12_500);
    }
}
