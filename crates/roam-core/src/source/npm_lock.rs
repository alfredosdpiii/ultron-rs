use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NpmLockCheckReport {
    pub ok: bool,
    pub problems: Vec<String>,
    pub read: Vec<PathBuf>,
}

/// Checks whether `node_modules/.package-lock.json` matches `package-lock.json`.
pub fn check_npm_lock_mismatch(root: &Path) -> NpmLockCheckReport {
    let wanted_path = root.join("package-lock.json");
    let installed_path = root.join("node_modules").join(".package-lock.json");
    let fix = format!("run `npm ci --ignore-scripts` in {}", root.display());

    let wanted = match load_lockfile(&wanted_path) {
        Ok(pkgs) => pkgs,
        Err(LockLoadError::Missing) => {
            return fail_report(format!("no package-lock.json in {}", root.display()), vec![]);
        }
        Err(LockLoadError::Invalid(e)) => {
            return fail_report(
                format!("invalid package-lock.json in {}: {e}", root.display()),
                vec![wanted_path],
            );
        }
    };

    let installed = match load_lockfile(&installed_path) {
        Ok(pkgs) => pkgs,
        Err(LockLoadError::Missing) => {
            return fail_report(
                format!(
                    "nothing installed in {} (no node_modules/.package-lock.json): {fix}",
                    root.display()
                ),
                vec![wanted_path],
            );
        }
        Err(LockLoadError::Invalid(e)) => {
            return fail_report(
                format!("invalid node_modules/.package-lock.json in {}: {e}", root.display()),
                vec![wanted_path, installed_path],
            );
        }
    };

    let differing = diff_lock_packages(&wanted, &installed);
    let read = vec![wanted_path, installed_path];
    if differing.is_empty() {
        return NpmLockCheckReport {
            ok: true,
            problems: Vec::new(),
            read,
        };
    }
    fail_report(
        format!(
            "the installed packages differ from package-lock.json ({}): {fix}",
            differing.join(", ")
        ),
        read,
    )
}

enum LockLoadError {
    Missing,
    Invalid(String),
}

fn load_lockfile(path: &Path) -> Result<BTreeMap<String, Value>, LockLoadError> {
    let text = std::fs::read_to_string(path).map_err(|_| LockLoadError::Missing)?;
    let val: Value = serde_json::from_str(&text).map_err(|e| LockLoadError::Invalid(e.to_string()))?;
    let mut out = BTreeMap::new();
    if let Some(obj) = val.get("packages").and_then(Value::as_object) {
        for (k, v) in obj {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(out)
}

fn diff_lock_packages(wanted: &BTreeMap<String, Value>, installed: &BTreeMap<String, Value>) -> Vec<String> {
    const KEYS: &[&str] = &["version", "resolved", "integrity"];
    wanted
        .iter()
        .filter(|(pkg, _)| !pkg.is_empty())
        .filter(|(pkg, w)| {
            let Some(inst) = installed.get(*pkg) else {
                return true;
            };
            KEYS.iter().any(|k| w.get(*k).is_some() && inst.get(*k) != w.get(*k))
        })
        .map(|(pkg, _)| {
            pkg.rsplit_once("node_modules/")
                .map_or(pkg.as_str(), |(_, t)| t)
                .to_owned()
        })
        .collect()
}

fn fail_report(problem: String, read: Vec<PathBuf>) -> NpmLockCheckReport {
    NpmLockCheckReport {
        ok: false,
        problems: vec![problem],
        read,
    }
}
