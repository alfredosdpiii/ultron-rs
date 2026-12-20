//! `review.loki`: Loki's core rule pack over a review's changed files, for the deterministic stage of the engine
//! (`autoreview_static.py`). Each change is `[path, old text, new text]`; the reply is Loki's net-new findings
//! (`path:line: rule: message`), so a credential or conflict marker the base commit already had is not this
//! change's. The repository's own `.loki/` policy is not read: a review checks every repository with the same rules.

use kernel_apis::{ApiModule, Request};
use ultron_json::{JsonMap, JsonValue};

/// Changes one scan takes at most.
pub const MAX_CHANGES: usize = 200;

pub struct LokiScan;

impl LokiScan {
    fn scan(payload: &JsonMap) -> Result<JsonValue, String> {
        let changes = payload
            .get("changes")
            .and_then(JsonValue::as_array)
            .ok_or("review.loki needs changes: [[path, old, new], ...]")?;
        let mut parsed = Vec::new();
        for change in changes.iter().take(MAX_CHANGES) {
            let triple = change.as_array().filter(|items| items.len() == 3);
            let text = |index: usize| triple.and_then(|items| items[index].as_str()).map(str::to_string);
            match (text(0), text(1), text(2)) {
                (Some(path), Some(old), Some(new)) if !path.is_empty() => parsed.push((path, old, new)),
                _ => return Err("review.loki: each change is [path, old text, new text]".into()),
            }
        }
        let mut violations = loki::rules::content_rule_violations(&parsed, false)
            .map_err(|error| format!("loki: {}", error.describe()))?;
        let fallback = loki::rules::content_rule_violations(&parsed, true)
            .map_err(|error| format!("loki: {}", error.describe()))?;
        for item in fallback {
            if !violations.contains(&item) {
                violations.push(item);
            }
        }
        Self::append_hygiene(&parsed, &mut violations);
        Self::append_js_fallback(&parsed, &mut violations);
        let mut response = JsonMap::new();
        response.insert(
            "violations".into(),
            JsonValue::Array(violations.into_iter().map(JsonValue::String).collect()),
        );
        Ok(JsonValue::Object(response))
    }

    fn push_unique(violations: &mut Vec<String>, note: String) {
        if !violations.contains(&note) {
            violations.push(note);
        }
    }

    fn added_line_numbers(old_text: &str, new_text: &str) -> std::collections::HashSet<usize> {
        let old_lines = loki::py::splitlines(old_text, false);
        let new_lines = loki::py::splitlines(new_text, false);
        let mut added = std::collections::HashSet::new();
        for (tag, _, _, j1, j2) in loki::py::opcodes(&old_lines, &new_lines) {
            if tag == "insert" || tag == "replace" {
                added.extend((j1 + 1)..=j2);
            }
        }
        added
    }

    fn push_findings<T>(
        violations: &mut Vec<String>,
        path: &str,
        items: impl IntoIterator<Item = T>,
        format_item: impl Fn(T) -> (usize, &'static str, String),
    ) {
        for item in items {
            let (line, rule, message) = format_item(item);
            Self::push_unique(violations, format!("{path}:{line}: {rule}: {message}"));
        }
    }

    fn push_all(violations: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
        for note in items {
            Self::push_unique(violations, note);
        }
    }

    fn append_policy_checks(path: &str, old_text: &str, new_text: &str, violations: &mut Vec<String>) {
        let before = (!old_text.is_empty()).then_some(old_text);
        let checks = [
            loki::trojan::check_invisible_unicode(path, new_text),
            loki::trojan::check_cuckoo_config(path, old_text, new_text),
            loki::reward_hack::check_assertion_weakening(path, before, new_text),
            loki::reward_hack::check_suppression_dodge(path, before, new_text),
            loki::pr_rules::check_pr_rules(path, before, new_text),
            loki::infra_rules::check_infra_write_rules(path, before, new_text),
            loki::schema_guard::check_vacuous_authz(path, before, new_text),
        ];
        Self::push_all(violations, checks.into_iter().flatten());
    }

    fn append_file_hygiene(
        path: &str,
        old_text: &str,
        new_text: &str,
        squiggles: &[loki::hygiene::Squiggle],
        violations: &mut Vec<String>,
    ) {
        let added = Self::added_line_numbers(old_text, new_text);
        let ratchet = loki::ratchet::check_cc_regression(old_text, new_text)
            .into_iter()
            .chain(loki::ratchet::check_god_growth(old_text, new_text))
            .chain(loki::ratchet::check_intra_file_clones(new_text, &added));

        Self::push_findings(
            violations,
            path,
            loki::diffguard::check_diff(path, old_text, new_text),
            |f| (f.line, f.rule, f.message),
        );
        Self::push_findings(violations, path, ratchet, |f| (f.line, f.rule, f.message));
        Self::push_findings(
            violations,
            path,
            loki::deadcode::check_dead_and_wrappers(path, old_text, new_text),
            |f| (f.line, f.rule, f.message),
        );

        let datamodel = loki::datamodel::check_data_clumps(path, old_text, new_text)
            .into_iter()
            .chain(loki::datamodel::check_stringly_typed_records(path, old_text, new_text))
            .chain(loki::datamodel::check_untyped_record_fields(path, old_text, new_text))
            .chain(loki::datamodel::check_loose_python_types(path, old_text, new_text))
            .chain(loki::datamodel::check_mutable_call_state(path, old_text, new_text))
            .chain(loki::datamodel::check_anonymous_dispatch_handlers(
                path, old_text, new_text,
            ));
        Self::push_findings(violations, path, datamodel, |f| (f.line, f.rule, f.message));

        Self::append_policy_checks(path, old_text, new_text, violations);

        let advisories = [
            loki::hygiene::notes(path, old_text, new_text, squiggles, loki::hygiene::Level::On),
            loki::shape::check_shape_anomalies(path, old_text, new_text),
            loki::fn_shape_model::check_fn_shape_outliers(path, new_text),
            loki::squint_jepa::check_squint_anomalies(path, new_text),
            loki::wl_hash::find_intra_file_clones(path, new_text),
        ];
        Self::push_all(violations, advisories.into_iter().flatten());
    }

    fn append_hygiene(parsed: &[(String, String, String)], violations: &mut Vec<String>) {
        let mut code_files = Vec::new();
        for entry in parsed {
            let (path, old_text, new_text) = entry;
            if new_text.is_empty() {
                continue;
            }
            if loki::rules::language(path).is_some() {
                code_files.push(entry);
            } else {
                Self::append_policy_checks(path, old_text, new_text, violations);
            }
        }
        if code_files.is_empty() {
            return;
        }
        let texts: Vec<&str> = code_files.iter().map(|(_, _, new_text)| new_text.as_str()).collect();
        let Ok(scored) = loki::hygiene::score(&texts, loki::proc::Deadline::after(5.0)) else {
            return;
        };
        for ((path, old_text, new_text), squiggles) in code_files.iter().zip(scored) {
            Self::append_file_hygiene(path, old_text, new_text, &squiggles, violations);
        }
    }

    fn scan_js_fallback_file(
        path: &str,
        old_text: &str,
        new_text: &str,
        debugger: &ultron_regex::Regex,
        empty_catch: &ultron_regex::Regex,
        violations: &mut Vec<String>,
    ) {
        let added = (!old_text.is_empty()).then(|| Self::added_line_numbers(old_text, new_text));
        for (index, line) in loki::py::splitlines(new_text, false).iter().enumerate() {
            let line_no = index + 1;
            if added.as_ref().is_some_and(|set| !set.contains(&line_no)) {
                continue;
            }
            if debugger.is_match(line) {
                let note = format!("{path}:{line_no}: no-debugger: debugger statement");
                Self::push_unique(violations, note);
            }
            if empty_catch.is_match(line) {
                let note = format!("{path}:{line_no}: no-empty: empty catch block swallows the error");
                Self::push_unique(violations, note);
            }
        }
    }

    fn append_js_fallback(parsed: &[(String, String, String)], violations: &mut Vec<String>) {
        let debugger = ultron_regex::Regex::new(r"\bdebugger\b\s*;?").expect("static pattern");
        let empty_catch =
            ultron_regex::Regex::new(r"\bcatch\b(?:\s*\([^)]*\))?\s*\{\s*\}").expect("static pattern");
        for (path, old_text, new_text) in parsed {
            let is_js_ts = matches!(loki::rules::language(path), Some("javascript" | "typescript"));
            if !is_js_ts || new_text.is_empty() {
                continue;
            }
            Self::scan_js_fallback_file(path, old_text, new_text, &debugger, &empty_catch, violations);
        }
    }
}

impl ApiModule for LokiScan {
    fn prefixes(&self) -> &[&str] {
        &["review.loki"]
    }

    fn handle(&self, request: &Request<'_>) -> Result<JsonValue, String> {
        match request.kind {
            "review.loki" => Self::scan(request.payload),
            other => Err(format!("Unknown review request: {other}")),
        }
    }
}
