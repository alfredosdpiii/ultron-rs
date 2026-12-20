//! In-process `protect_write` and `hook` guardrail checks returning [`Report`].

use crate::{CheckError, MAX_VIOLATIONS, config, hygiene, leases, py, rules, trojan};
use std::path::{Component, Path};
use ultron_json::{JsonMap, JsonValue};

pub const NOT_CHECKED: &str = "NOT CHECKED";
const ADVISORY_LABEL: &str = "loki: advisory (not blocking):";
const POLICY_CHANGE_MARKER: &str = "protected file: .loki/";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    pub blocking: Vec<String>,
    pub warnings: Vec<String>,
}

impl Report {
    pub fn new(mut blocking: Vec<String>, mut warnings: Vec<String>) -> Self {
        blocking.truncate(MAX_VIOLATIONS);
        let mut seen = Vec::new();
        warnings.retain(|item| {
            !seen.contains(item) && {
                seen.push(item.clone());
                true
            }
        });
        Self { blocking, warnings }
    }

    pub fn blocked(&self) -> bool {
        !self.blocking.is_empty()
    }

    pub fn blocked_by_policy_changes(&self) -> bool {
        self.blocked()
            && self
                .blocking
                .iter()
                .all(|finding| finding.contains(POLICY_CHANGE_MARKER))
    }

    pub fn advisory(&self) -> impl Iterator<Item = &String> {
        self.warnings
            .iter()
            .filter(|warning| !warning.starts_with(NOT_CHECKED))
    }

    pub fn not_checked(&self) -> impl Iterator<Item = &String> {
        self.warnings
            .iter()
            .filter(|warning| warning.starts_with(NOT_CHECKED))
    }

    pub fn refusal_lines(&self) -> Vec<String> {
        let advisory: Vec<&String> = self.advisory().collect();
        let label = (!advisory.is_empty()).then(|| ADVISORY_LABEL.to_string());
        self.blocking
            .iter()
            .cloned()
            .chain(label)
            .chain(advisory.into_iter().cloned())
            .chain(self.not_checked().cloned())
            .take(MAX_VIOLATIONS)
            .collect()
    }

    pub fn json(&self, command: &str) -> JsonValue {
        let mut doc = JsonMap::new();
        doc.insert("command".into(), JsonValue::from(command));
        doc.insert("blocked".into(), JsonValue::Bool(self.blocked()));
        doc.insert(
            "blocking".into(),
            JsonValue::Array(self.blocking.iter().cloned().map(JsonValue::from).collect()),
        );
        doc.insert(
            "warnings".into(),
            JsonValue::Array(self.warnings.iter().cloned().map(JsonValue::from).collect()),
        );
        JsonValue::Object(doc)
    }
}

fn load_policy(root: &Path) -> Result<config::Config, CheckError> {
    config::load_config(root).map_err(|err| match err {
        config::ConfigError::Invalid(msg) => CheckError::Value(msg),
        config::ConfigError::Guard(kind, msg) => CheckError::Guard(kind, msg),
    })
}

fn normalize_relative(file: &str) -> Result<String, CheckError> {
    let trimmed = file.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(CheckError::Value("empty or invalid file path".into()));
    }
    let path = Path::new(&trimmed);
    for comp in path.components() {
        if matches!(comp, Component::ParentDir | Component::RootDir | Component::Prefix(_)) {
            return Err(CheckError::Value(format!(
                "path escapes repository root: {file}"
            )));
        }
    }
    Ok(trimmed.trim_start_matches("./").to_string())
}

fn is_protected(relative: &str, cfg: &config::Config) -> bool {
    if relative == ".loki" || relative.starts_with(".loki/") {
        return true;
    }
    for pattern in config::protected_patterns(cfg) {
        if py::fnmatch(relative, &pattern) {
            return true;
        }
    }
    false
}

pub fn protect_write(root: &Path, file: &str, content: &str) -> Result<Report, CheckError> {
    let cfg = load_policy(root)?;
    let relative = normalize_relative(file)?;
    let mut blocking = Vec::new();

    if is_protected(&relative, &cfg) {
        blocking.push(format!(
            "loki: protected file: {relative} (edit policy outside agent sessions)"
        ));
        return Ok(Report::new(blocking, Vec::new()));
    }

    let session_id = std::env::var("LOKI_SESSION_ID").unwrap_or_else(|_| "default".to_string());
    if let Some(conflict) = leases::check_lease_conflict(root, &relative, &session_id) {
        blocking.push(conflict);
    }

    let old_text = std::fs::read_to_string(root.join(&relative)).unwrap_or_default();
    blocking.extend(trojan::check_invisible_unicode(&relative, content));
    blocking.extend(trojan::check_cuckoo_config(&relative, &old_text, content));

    let changes = vec![(relative, old_text, content.to_string())];
    blocking.extend(rules::content_rule_violations(&changes, false)?);

    Ok(Report::new(blocking, Vec::new()))
}

pub fn hook(
    root: &Path,
    files: &[String],
    _python: Option<&str>,
) -> Result<Report, CheckError> {
    let cfg = load_policy(root)?;
    let mut blocking = Vec::new();
    let mut changes = Vec::new();

    for raw in files {
        let relative = normalize_relative(raw)?;
        if is_protected(&relative, &cfg) {
            blocking.push(format!(
                "loki: protected file: {relative} (edit policy outside agent sessions)"
            ));
            continue;
        }

        let abs = root.join(&relative);
        let Ok(new_text) = std::fs::read_to_string(&abs) else {
            continue;
        };
        let rev_spec = format!("HEAD:{relative}");
        let old_text = crate::compat::git_output(root, &["show", &rev_spec])
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();

        blocking.extend(trojan::check_invisible_unicode(&relative, &new_text));
        blocking.extend(trojan::check_cuckoo_config(&relative, &old_text, &new_text));
        changes.push((relative, old_text, new_text));
    }

    blocking.extend(rules::content_rule_violations(&changes, false)?);
    let warnings = collect_hook_hygiene(&changes);
    Ok(Report::new(blocking, warnings))
}

fn collect_hook_hygiene(changes: &[rules::Change]) -> Vec<String> {
    let hygiene_env = std::env::var(hygiene::HYGIENE_ENV).ok();
    let hygiene_level = hygiene::level(hygiene_env.as_deref(), &JsonMap::new());
    if hygiene_level == hygiene::Level::Off {
        return Vec::new();
    }

    let mut warnings = Vec::new();
    for (relative, old_text, new_text) in changes {
        if rules::language(relative).is_none() {
            continue;
        }
        let Ok(scored) = hygiene::score(&[new_text.as_str()], crate::proc::Deadline::after(5.0))
        else {
            continue;
        };
        let Some(squiggles) = scored.first() else {
            continue;
        };
        warnings.extend(hygiene::notes(
            relative,
            old_text,
            new_text,
            squiggles,
            hygiene_level,
        ));
    }
    warnings
}
