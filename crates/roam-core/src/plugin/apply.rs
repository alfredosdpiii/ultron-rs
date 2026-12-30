use crate::id::PluginId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseBuildFingerprint {
    pub build_hash: String,
    pub binary_version: String,
    #[serde(default)]
    pub base_files: BTreeMap<String, String>,
}

impl BaseBuildFingerprint {
    pub fn new(
        build_hash: impl Into<String>,
        binary_version: impl Into<String>,
        base_files: BTreeMap<String, String>,
    ) -> Self {
        Self {
            build_hash: build_hash.into(),
            binary_version: binary_version.into(),
            base_files,
        }
    }

    pub fn from_base_files(binary_version: impl Into<String>, base_files: BTreeMap<String, String>) -> Self {
        let version = binary_version.into();
        let build_hash = compute_fingerprint_hex(&version, &base_files);
        Self {
            build_hash,
            binary_version: version,
            base_files,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshot {
    pub plugin_id: PluginId,
    pub content_hash: String,
    pub is_builtin_rust: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ApplyDiff {
    NoChange,
    HotReload {
        added: Vec<PluginId>,
        updated: Vec<PluginId>,
        removed: Vec<PluginId>,
    },
    RestartRequired {
        reason: String,
        changed_base_files: Vec<String>,
        previous_build: String,
        next_build: String,
    },
}

impl ApplyDiff {
    pub fn restart_needed(&self) -> bool {
        matches!(self, Self::RestartRequired { .. })
    }
}

pub fn plan_apply_diff(
    current_build: &BaseBuildFingerprint,
    next_build: &BaseBuildFingerprint,
    current_plugins: &[PluginSnapshot],
    next_plugins: &[PluginSnapshot],
) -> ApplyDiff {
    let mut changed_base_files = BTreeSet::new();
    for (path, hash) in &current_build.base_files {
        if next_build.base_files.get(path) != Some(hash) {
            changed_base_files.insert(path.clone());
        }
    }
    for path in next_build.base_files.keys() {
        if !current_build.base_files.contains_key(path) {
            changed_base_files.insert(path.clone());
        }
    }

    if current_build.build_hash != next_build.build_hash
        || current_build.binary_version != next_build.binary_version
        || !changed_base_files.is_empty()
    {
        let reason = if current_build.binary_version != next_build.binary_version {
            format!(
                "base binary version changed ({} -> {})",
                current_build.binary_version, next_build.binary_version
            )
        } else if !changed_base_files.is_empty() {
            format!("{} base code file(s) changed", changed_base_files.len())
        } else {
            "base build fingerprint changed".to_owned()
        };
        return ApplyDiff::RestartRequired {
            reason,
            changed_base_files: changed_base_files.into_iter().collect(),
            previous_build: current_build.build_hash.clone(),
            next_build: next_build.build_hash.clone(),
        };
    }

    let cur_map: BTreeMap<&PluginId, &PluginSnapshot> = current_plugins.iter().map(|p| (&p.plugin_id, p)).collect();
    let next_map: BTreeMap<&PluginId, &PluginSnapshot> = next_plugins.iter().map(|p| (&p.plugin_id, p)).collect();

    let mut changed_builtins = Vec::new();
    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut removed = Vec::new();

    for (id, next_snap) in &next_map {
        match cur_map.get(id) {
            None => {
                if next_snap.is_builtin_rust {
                    changed_builtins.push(id.as_str().to_owned());
                } else {
                    added.push((*id).clone());
                }
            }
            Some(cur_snap) => {
                if cur_snap.content_hash != next_snap.content_hash
                    || cur_snap.is_builtin_rust != next_snap.is_builtin_rust
                {
                    if cur_snap.is_builtin_rust || next_snap.is_builtin_rust {
                        changed_builtins.push(id.as_str().to_owned());
                    } else {
                        updated.push((*id).clone());
                    }
                }
            }
        }
    }
    for (id, cur_snap) in &cur_map {
        if !next_map.contains_key(id) {
            if cur_snap.is_builtin_rust {
                changed_builtins.push(id.as_str().to_owned());
            } else {
                removed.push((*id).clone());
            }
        }
    }

    if !changed_builtins.is_empty() {
        changed_builtins.sort();
        return ApplyDiff::RestartRequired {
            reason: format!(
                "in-process built-in Rust facet(s) changed: {}",
                changed_builtins.join(", ")
            ),
            changed_base_files: changed_builtins,
            previous_build: current_build.build_hash.clone(),
            next_build: next_build.build_hash.clone(),
        };
    }

    if added.is_empty() && updated.is_empty() && removed.is_empty() {
        ApplyDiff::NoChange
    } else {
        added.sort();
        updated.sort();
        removed.sort();
        ApplyDiff::HotReload {
            added,
            updated,
            removed,
        }
    }
}

fn compute_fingerprint_hex(version: &str, base_files: &BTreeMap<String, String>) -> String {
    // 128-bit split FNV-1a digest over canonical sorted (path, hash) records keeps roam-core dep-free.
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    let mix = |acc1: &mut u64, acc2: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *acc1 ^= u64::from(b);
            *acc1 = acc1.wrapping_mul(0x0100_0000_01b3);
            *acc2 = acc2.wrapping_mul(0x0100_0000_01b3);
            *acc2 ^= u64::from(b).wrapping_add(0x9e);
        }
    };
    mix(&mut h1, &mut h2, version.as_bytes());
    mix(&mut h1, &mut h2, b"\0");
    for (path, hash) in base_files {
        mix(&mut h1, &mut h2, path.as_bytes());
        mix(&mut h1, &mut h2, b"=");
        mix(&mut h1, &mut h2, hash.as_bytes());
        mix(&mut h1, &mut h2, b"\n");
    }
    format!("{h1:016x}{h2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_build_and_builtin_edits_require_restart_while_third_party_hot_reloads() {
        let mut files1 = BTreeMap::new();
        files1.insert("src/server.rs".to_owned(), "aaa".to_owned());
        let b1 = BaseBuildFingerprint::from_base_files("1.0.2", files1.clone());

        let mut files2 = files1.clone();
        files2.insert("src/server.rs".to_owned(), "bbb".to_owned());
        let b2 = BaseBuildFingerprint::from_base_files("1.0.2", files2);

        let diff_base = plan_apply_diff(&b1, &b2, &[], &[]);
        assert!(diff_base.restart_needed());
        assert!(matches!(diff_base, ApplyDiff::RestartRequired { .. }));

        let p_builtin_v1 = PluginSnapshot {
            plugin_id: "pi.things".parse().unwrap(),
            content_hash: "h1".to_owned(),
            is_builtin_rust: true,
        };
        let p_builtin_v2 = PluginSnapshot {
            plugin_id: "pi.things".parse().unwrap(),
            content_hash: "h2".to_owned(),
            is_builtin_rust: true,
        };
        assert!(plan_apply_diff(&b1, &b1, std::slice::from_ref(&p_builtin_v1), &[p_builtin_v2]).restart_needed());

        let p_third_v1 = PluginSnapshot {
            plugin_id: "acme.widget".parse().unwrap(),
            content_hash: "w1".to_owned(),
            is_builtin_rust: false,
        };
        let p_third_v2 = PluginSnapshot {
            plugin_id: "acme.widget".parse().unwrap(),
            content_hash: "w2".to_owned(),
            is_builtin_rust: false,
        };
        let hot = plan_apply_diff(
            &b1,
            &b1,
            &[p_builtin_v1.clone(), p_third_v1],
            &[p_builtin_v1, p_third_v2],
        );
        assert!(!hot.restart_needed());
        assert!(matches!(hot, ApplyDiff::HotReload { updated, .. } if updated.len() == 1));
    }
}
