//! Diff classification for Ultron Roam live generation apply vs supervisor base restart.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

const RESTART_PATH_PREFIXES: &[&str] = &[
    "crates/roam-plugins/src/builtin/",
    "crates/roam-server/",
    "crates/roam-core/",
    "crates/roam-data/",
    "crates/roam-cli/",
    "packages/roam-sdk/",
];

const RESTART_HOST_MANIFESTS: &[&str] = &[
    "Cargo.lock",
    "apps/roam-web/package.json",
    "apps/roam-web/pnpm-lock.yaml",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApplyDiff {
    NoOp,
    LiveReload {
        affected_plugins: Vec<String>,
        changed_paths: Vec<String>,
        reason: String,
    },
    RestartRequired {
        restart_paths: Vec<String>,
        reason: String,
    },
}

impl ApplyDiff {
    pub fn restart_needed(&self) -> bool {
        matches!(self, Self::RestartRequired { .. })
    }

    pub fn is_noop(&self) -> bool {
        matches!(self, Self::NoOp)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginFileTree {
    pub plugin_id: String,
    pub plugin_dir: PathBuf,
    pub schema_version: u32,
    pub is_builtin_rust: bool,
    pub files: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplySnapshot {
    pub binary_version: String,
    pub base_files: BTreeMap<String, String>,
    pub plugins: BTreeMap<String, PluginFileTree>,
}

impl ApplySnapshot {
    pub fn new(binary_version: impl Into<String>) -> Self {
        Self {
            binary_version: binary_version.into(),
            base_files: BTreeMap::new(),
            plugins: BTreeMap::new(),
        }
    }
}

pub fn is_restart_required_path(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    norm.ends_with(".rs")
        || RESTART_PATH_PREFIXES.iter().any(|prefix| norm.starts_with(prefix))
        || RESTART_HOST_MANIFESTS.contains(&norm.as_str())
}

#[derive(Default)]
struct DiffAccumulator {
    restart_paths: BTreeSet<String>,
    restart_reasons: Vec<String>,
    affected_plugins: BTreeSet<String>,
    changed_paths: BTreeSet<String>,
}

impl DiffAccumulator {
    fn record_third_party_paths<'a>(&mut self, plugin_id: &str, rel_paths: impl Iterator<Item = &'a str>) {
        self.affected_plugins.insert(plugin_id.to_owned());
        for rel in rel_paths {
            let full = format!("{plugin_id}/{rel}");
            if is_restart_required_path(rel) {
                self.restart_paths.insert(full);
            } else {
                self.changed_paths.insert(full);
            }
        }
    }

    fn record_plugin_delta(
        &mut self,
        plugin_id: &str,
        current: Option<&PluginFileTree>,
        next: Option<&PluginFileTree>,
    ) {
        match (current, next) {
            (None, Some(added)) if added.is_builtin_rust => {
                self.restart_paths
                    .insert(format!("crates/roam-plugins/src/builtin/{plugin_id}"));
                self.restart_reasons
                    .push(format!("built-in Rust facet {plugin_id} added"));
            }
            (None, Some(added)) => {
                self.record_third_party_paths(plugin_id, added.files.keys().map(String::as_str));
            }
            (Some(removed), None) if removed.is_builtin_rust => {
                self.restart_paths
                    .insert(format!("crates/roam-plugins/src/builtin/{plugin_id}"));
                self.restart_reasons
                    .push(format!("built-in Rust facet {plugin_id} removed"));
            }
            (Some(removed), None) => {
                self.affected_plugins.insert(plugin_id.to_owned());
                for rel in removed.files.keys() {
                    self.changed_paths.insert(format!("{plugin_id}/{rel}"));
                }
            }
            (Some(cur), Some(nxt)) => self.record_modified_plugin(plugin_id, cur, nxt),
            (None, None) => {}
        }
    }

    fn record_modified_plugin(&mut self, plugin_id: &str, cur: &PluginFileTree, nxt: &PluginFileTree) {
        if cur.schema_version != nxt.schema_version {
            self.restart_paths.insert(format!("{plugin_id}/plugin.json"));
            self.restart_reasons.push(format!(
                "incompatible schema version change for {plugin_id} (v{} -> v{})",
                cur.schema_version, nxt.schema_version
            ));
        }
        let mut diff_rel = BTreeSet::new();
        collect_changed_map_keys(&cur.files, &nxt.files, &mut diff_rel);
        if diff_rel.is_empty() {
            return;
        }
        if cur.is_builtin_rust || nxt.is_builtin_rust {
            for rel in diff_rel {
                self.restart_paths
                    .insert(format!("crates/roam-plugins/src/builtin/{plugin_id}/{rel}"));
            }
            self.restart_reasons
                .push(format!("built-in Rust facet {plugin_id} modified"));
            return;
        }
        self.record_third_party_paths(plugin_id, diff_rel.iter().map(String::as_str));
    }

    fn into_diff(self) -> ApplyDiff {
        if !self.restart_paths.is_empty() {
            let paths_vec: Vec<String> = self.restart_paths.into_iter().collect();
            let reason = if self.restart_reasons.is_empty() {
                format!(
                    "{} base/host path(s) changed; supervisor restart required",
                    paths_vec.len()
                )
            } else {
                self.restart_reasons.join("; ")
            };
            return ApplyDiff::RestartRequired {
                restart_paths: paths_vec,
                reason,
            };
        }
        if self.affected_plugins.is_empty() && self.changed_paths.is_empty() {
            return ApplyDiff::NoOp;
        }
        let plugins_vec: Vec<String> = self.affected_plugins.into_iter().collect();
        let paths_vec: Vec<String> = self.changed_paths.into_iter().collect();
        let reason = format!(
            "live reload for {} third-party plugin(s) ({} file(s) changed)",
            plugins_vec.len(),
            paths_vec.len()
        );
        ApplyDiff::LiveReload {
            affected_plugins: plugins_vec,
            changed_paths: paths_vec,
            reason,
        }
    }
}

pub fn classify_apply_diff(current: &ApplySnapshot, next: &ApplySnapshot) -> ApplyDiff {
    let mut acc = DiffAccumulator::default();

    if current.binary_version != next.binary_version {
        acc.restart_paths.insert("ultron-roam".to_owned());
        acc.restart_reasons.push(format!(
            "base binary version changed ({} -> {})",
            current.binary_version, next.binary_version
        ));
    }

    collect_changed_map_keys(&current.base_files, &next.base_files, &mut acc.restart_paths);

    let all_plugin_ids: BTreeSet<&String> = current.plugins.keys().chain(next.plugins.keys()).collect();
    for plugin_id in all_plugin_ids {
        acc.record_plugin_delta(plugin_id, current.plugins.get(plugin_id), next.plugins.get(plugin_id));
    }

    acc.into_diff()
}

fn collect_changed_map_keys(
    current: &BTreeMap<String, String>,
    next: &BTreeMap<String, String>,
    out: &mut BTreeSet<String>,
) {
    for (key, val) in current {
        if next.get(key) != Some(val) {
            out.insert(key.clone());
        }
    }
    for key in next.keys() {
        if !current.contains_key(key) {
            out.insert(key.clone());
        }
    }
}

fn digest_bytes_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn scan_directory_digests(root: &Path, skip_prefixes: &[&str]) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    if !root.exists() {
        return Ok(files);
    }
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = entry.map_err(|err| format!("walkdir error in {}: {err}", root.display()))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .map_err(|err| format!("strip_prefix error: {err}"))?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if skip_prefixes.iter().any(|prefix| rel_str.starts_with(prefix)) {
            continue;
        }
        let bytes =
            std::fs::read(entry.path()).map_err(|err| format!("failed to read {}: {err}", entry.path().display()))?;
        files.insert(rel_str, digest_bytes_hex(&bytes));
    }
    Ok(files)
}

pub fn scan_plugin_tree(plugin_dir: &Path) -> Result<PluginFileTree, String> {
    let manifest_path = plugin_dir.join("plugin.json");
    let raw_manifest = std::fs::read_to_string(&manifest_path)
        .map_err(|err| format!("failed to read {}: {err}", manifest_path.display()))?;
    let manifest: serde_json::Value = serde_json::from_str(&raw_manifest)
        .map_err(|err| format!("invalid JSON in {}: {err}", manifest_path.display()))?;
    let plugin_id = manifest
        .get("name")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("missing string `name` in {}", manifest_path.display()))?
        .to_owned();
    let schema_version = manifest
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(1);

    let files = scan_directory_digests(plugin_dir, &["node_modules/", ".git/"])?;
    Ok(PluginFileTree {
        plugin_id,
        plugin_dir: plugin_dir.to_path_buf(),
        schema_version,
        is_builtin_rust: false,
        files,
    })
}

pub fn scan_base_watch_dir(base_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    scan_directory_digests(base_dir, &["target/", ".git/"])
}
