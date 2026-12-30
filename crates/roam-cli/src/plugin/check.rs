//! Offline validation for third-party v1 Roam plugins (`ultron-roam plugin check`).

use roam_core::plugin::parse_manifest_json;
use roam_core::ports::plugins::PluginOrigin;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::Path;

pub const MANIFEST_FILE: &str = "plugin.json";
pub const PACKAGE_FILE: &str = "package.json";

pub const HOST_PACKAGES: &[&str] = &[
    "@earendil-works/pi-roam",
    "@ultron/roam",
    "react",
    "react-dom",
    "@base-ui/react",
    "marked",
];

const HOST_PACKAGE_PREFIXES: &[&str] = &["@earendil-works/elanor-"];
const INSTALLED_DEP_FIELDS: &[&str] = &["dependencies", "optionalDependencies"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingLevel {
    Error,
    Warning,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckFinding {
    pub level: FindingLevel,
    pub path: String,
    pub text: String,
}

impl CheckFinding {
    pub fn error(path: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            level: FindingLevel::Error,
            path: path.into(),
            text: text.into(),
        }
    }

    pub fn warning(path: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            level: FindingLevel::Warning,
            path: path.into(),
            text: text.into(),
        }
    }
}

pub fn base_package_name(specifier: &str) -> String {
    if specifier.starts_with('@') {
        let mut parts = specifier.split('/');
        if let (Some(scope), Some(pkg)) = (parts.next(), parts.next()) {
            return format!("{scope}/{pkg}");
        }
        return specifier.to_owned();
    }
    specifier.split('/').next().unwrap_or(specifier).to_owned()
}

pub fn is_host_package(name: &str) -> bool {
    let base = base_package_name(name);
    if HOST_PACKAGES.contains(&base.as_str()) {
        return true;
    }
    HOST_PACKAGE_PREFIXES.iter().any(|prefix| base.starts_with(prefix))
}

pub fn is_reserved_plugin_name(name: &str) -> bool {
    name == "pi" || name.starts_with("pi.")
}

pub fn check_plugin_dir(dir: &Path, roam_version: &str) -> Vec<CheckFinding> {
    let mut findings = Vec::new();
    let Ok(real_dir) = std::fs::canonicalize(dir) else {
        findings.push(CheckFinding::error(
            dir.display().to_string(),
            format!("{} is not an existing folder", dir.display()),
        ));
        return findings;
    };
    if !real_dir.is_dir() {
        findings.push(CheckFinding::error(
            real_dir.display().to_string(),
            "target path is not a directory",
        ));
        return findings;
    }

    check_root_nesting(&real_dir, &mut findings);
    check_manifest_file(&real_dir, roam_version, &mut findings);
    check_package_json(&real_dir, &mut findings);
    check_entrypoint_sync_declaration(&real_dir, &mut findings);
    findings
}

fn check_root_nesting(real_dir: &Path, findings: &mut Vec<CheckFinding>) {
    for ancestor in real_dir.ancestors().skip(1) {
        if ancestor.join(MANIFEST_FILE).is_file() {
            findings.push(CheckFinding::error(
                real_dir.display().to_string(),
                format!(
                    "root nesting violation: nested inside plugin root {}",
                    ancestor.display()
                ),
            ));
            break;
        }
    }
}

fn check_manifest_file(real_dir: &Path, roam_version: &str, findings: &mut Vec<CheckFinding>) {
    let manifest_path = real_dir.join(MANIFEST_FILE);
    let Ok(bytes) = std::fs::read(&manifest_path) else {
        findings.push(CheckFinding::error(MANIFEST_FILE, "missing plugin.json"));
        return;
    };

    if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
        && let Some(name) = parsed.get("name").and_then(Value::as_str)
        && is_reserved_plugin_name(name)
    {
        findings.push(CheckFinding::error(
            MANIFEST_FILE,
            format!("reserved-namespace: third-party plugin cannot use reserved name \"{name}\""),
        ));
        return;
    }

    match parse_manifest_json(&bytes, PluginOrigin::Yours, roam_version) {
        Ok(spec) => {
            if is_reserved_plugin_name(spec.manifest.name.as_str()) {
                findings.push(CheckFinding::error(
                    MANIFEST_FILE,
                    format!(
                        "reserved-namespace: third-party plugin cannot use reserved name \"{}\"",
                        spec.manifest.name.as_str()
                    ),
                ));
            }
            for warn in spec.warnings {
                findings.push(CheckFinding::warning(MANIFEST_FILE, warn));
            }
        }
        Err(err) => {
            findings.push(CheckFinding::error(MANIFEST_FILE, err.to_string()));
        }
    }
}

fn check_host_dependencies(obj: &Map<String, Value>, findings: &mut Vec<CheckFinding>) {
    for field in INSTALLED_DEP_FIELDS {
        let Some(deps) = obj.get(*field).and_then(Value::as_object) else {
            continue;
        };
        for dep_name in deps.keys() {
            if is_host_package(dep_name) {
                findings.push(CheckFinding::error(
                    PACKAGE_FILE,
                    format!("host package \"{dep_name}\" is forbidden in {field}; move it to peerDependencies"),
                ));
            }
        }
    }
}

fn check_package_json(real_dir: &Path, findings: &mut Vec<CheckFinding>) {
    let pkg_path = real_dir.join(PACKAGE_FILE);
    let Ok(raw) = std::fs::read_to_string(&pkg_path) else {
        findings.push(CheckFinding::error(PACKAGE_FILE, "missing package.json"));
        return;
    };
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            findings.push(CheckFinding::error(PACKAGE_FILE, format!("invalid JSON: {err}")));
            return;
        }
    };
    let Some(obj) = parsed.as_object() else {
        findings.push(CheckFinding::error(PACKAGE_FILE, "package.json must be a JSON object"));
        return;
    };

    if obj.get("type").and_then(Value::as_str) != Some("module") {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            "package.json must set \"type\": \"module\"",
        ));
    }
    check_host_dependencies(obj, findings);

    if let Some(exports) = obj.get("exports") {
        validate_exports_value(real_dir, exports, findings);
    } else {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            "package.json must declare \"exports\"",
        ));
    }
}

fn validate_export_entry(real_dir: &Path, key: &str, val: &Value, findings: &mut Vec<CheckFinding>) {
    if let Some(target) = val.as_str() {
        validate_export_target(real_dir, target, findings);
        return;
    }
    let Some(nested) = val.as_object() else {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            format!("exports[\"{key}\"] has unsupported target shape"),
        ));
        return;
    };
    for target in nested.values().filter_map(Value::as_str) {
        validate_export_target(real_dir, target, findings);
    }
}

fn validate_exports_value(real_dir: &Path, exports: &Value, findings: &mut Vec<CheckFinding>) {
    match exports {
        Value::String(target) => validate_export_target(real_dir, target, findings),
        Value::Object(map) => {
            for (key, val) in map {
                validate_export_entry(real_dir, key, val, findings);
            }
        }
        _ => findings.push(CheckFinding::error(
            PACKAGE_FILE,
            "exports must be a string or subpath object",
        )),
    }
}

fn validate_export_target(real_dir: &Path, target: &str, findings: &mut Vec<CheckFinding>) {
    let Some(rel) = target.strip_prefix("./") else {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            format!("export target \"{target}\" must start with \"./\""),
        ));
        return;
    };
    if rel.contains("..") {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            format!("export target \"{target}\" cannot traverse outside plugin root"),
        ));
        return;
    }
    if !real_dir.join(rel).is_file() {
        findings.push(CheckFinding::error(
            PACKAGE_FILE,
            format!("export target \"{target}\" does not exist"),
        ));
    }
}

fn check_entrypoint_sync_declaration(real_dir: &Path, findings: &mut Vec<CheckFinding>) {
    let candidates = ["plugin.mjs", "plugin.js", "plugin.ts"];
    let found = candidates.iter().find(|rel| real_dir.join(rel).is_file());
    let Some(entry_rel) = found else {
        findings.push(CheckFinding::error(
            "plugin.mjs",
            "missing plugin entrypoint (expected plugin.mjs, plugin.js, or plugin.ts)",
        ));
        return;
    };
    let Ok(source) = std::fs::read_to_string(real_dir.join(entry_rel)) else {
        findings.push(CheckFinding::error(*entry_rel, "cannot read plugin entrypoint"));
        return;
    };
    if source.contains("export async function register") {
        findings.push(CheckFinding::error(
            *entry_rel,
            "registration-order: register(api) must be synchronous, not async",
        ));
    } else if !source.contains("export function register") && !source.contains("export const register") {
        findings.push(CheckFinding::error(
            *entry_rel,
            "registration-order: plugin entrypoint must export synchronous register(api)",
        ));
    }
}
