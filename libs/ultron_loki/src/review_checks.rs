//! Deterministic static review checks invoked by `review::loki_scan`.

use crate::py;
use std::collections::{HashMap, HashSet};

fn added_lines_with_numbers<'a>(before: Option<&str>, after: &'a str) -> Vec<(usize, &'a str)> {
    let new_lines = py::splitlines(after, false);
    let Some(old_text) = before else {
        return new_lines
            .into_iter()
            .enumerate()
            .map(|(idx, line)| (idx + 1, line))
            .collect();
    };

    let old_lines = py::splitlines(old_text, false);
    let mut added = Vec::new();
    for (tag, _, _, j1, j2) in py::opcodes(&old_lines, &new_lines) {
        if tag == "insert" || tag == "replace" {
            for (idx, line) in new_lines[j1..j2].iter().enumerate() {
                added.push((j1 + idx + 1, *line));
            }
        }
    }
    added
}

pub mod reward_hack {
    use super::added_lines_with_numbers;

    const SUPPRESSION_MARKERS: [&str; 6] = [
        "# noqa",
        "# type: ignore",
        "@ts-ignore",
        "@ts-nocheck",
        "eslint-disable",
        "#[allow(clippy::all)]",
    ];

    fn is_test_file(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        lower.contains("test") || lower.contains("spec")
    }

    fn count_assertions(text: &str) -> usize {
        text.lines()
            .filter(|line| {
                let trimmed = line.trim();
                trimmed.starts_with("assert")
                    || trimmed.contains("assert_eq!")
                    || trimmed.contains("assert_ne!")
                    || trimmed.contains("expect(")
            })
            .count()
    }

    pub fn check_assertion_weakening(
        path: &str,
        before: Option<&str>,
        after: &str,
    ) -> Vec<String> {
        let Some(old_text) = before else {
            return Vec::new();
        };
        if !is_test_file(path) {
            return Vec::new();
        }
        let old_count = count_assertions(old_text);
        let new_count = count_assertions(after);
        if old_count > 0 && new_count == 0 {
            return vec![format!(
                "{path}:1: loki/assertion-weakening: all {old_count} test assertions were removed"
            )];
        }
        Vec::new()
    }

    pub fn check_suppression_dodge(
        path: &str,
        before: Option<&str>,
        after: &str,
    ) -> Vec<String> {
        let mut findings = Vec::new();
        for (line_no, line) in added_lines_with_numbers(before, after) {
            let Some(marker) = SUPPRESSION_MARKERS.iter().find(|tok| line.contains(**tok)) else {
                continue;
            };
            findings.push(format!(
                "{path}:{line_no}: loki/suppression-dodge: added lint suppression `{marker}`"
            ));
        }
        findings
    }
}

pub mod pr_rules {
    use super::added_lines_with_numbers;

    pub fn check_pr_rules(path: &str, before: Option<&str>, after: &str) -> Vec<String> {
        let mut findings = Vec::new();
        for (line_no, line) in added_lines_with_numbers(before, after) {
            let trimmed = line.trim();
            if trimmed.contains("verify=False") || trimmed.contains("danger_accept_invalid_certs(true)") {
                findings.push(format!(
                    "{path}:{line_no}: loki/tls-verify-disabled: TLS certificate verification disabled"
                ));
            }
        }
        findings
    }
}

pub mod infra_rules {
    use super::added_lines_with_numbers;

    fn is_infra_file(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        lower.contains("dockerfile")
            || lower.ends_with(".tf")
            || lower.ends_with(".yaml")
            || lower.ends_with(".yml")
    }

    pub fn check_infra_write_rules(path: &str, before: Option<&str>, after: &str) -> Vec<String> {
        if !is_infra_file(path) {
            return Vec::new();
        }

        let mut findings = Vec::new();
        for (line_no, line) in added_lines_with_numbers(before, after) {
            let trimmed = line.trim();
            if trimmed.contains("chmod 777") || trimmed.contains("0.0.0.0/0") {
                findings.push(format!(
                    "{path}:{line_no}: loki/infra-permissive: overly permissive infrastructure rule"
                ));
            }
        }
        findings
    }
}

pub mod schema_guard {
    use super::added_lines_with_numbers;

    pub fn check_vacuous_authz(path: &str, before: Option<&str>, after: &str) -> Vec<String> {
        if !path.to_ascii_lowercase().ends_with(".sql") {
            return Vec::new();
        }
        let mut findings = Vec::new();
        for (line_no, line) in added_lines_with_numbers(before, after) {
            let upper = line.to_ascii_uppercase();
            if upper.contains("USING (TRUE)") || upper.contains("WITH CHECK (TRUE)") {
                findings.push(format!(
                    "{path}:{line_no}: loki/vacuous-authz: RLS policy allows unrestricted access"
                ));
            }
        }
        findings
    }
}

pub mod ratchet {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RatchetFinding {
        pub line: usize,
        pub rule: &'static str,
        pub message: String,
    }

    pub fn check_cc_regression(_before: &str, _after: &str) -> Vec<RatchetFinding> {
        Vec::new()
    }

    pub fn check_god_growth(before: &str, after: &str) -> Vec<RatchetFinding> {
        let old_count = py::splitlines(before, false).len();
        let new_count = py::splitlines(after, false).len();
        if old_count >= 500 && new_count > old_count + 150 {
            return vec![RatchetFinding {
                line: 1,
                rule: "loki/god-file-growth",
                message: format!(
                    "file grew from {old_count} to {new_count} lines; split cohesive helpers"
                ),
            }];
        }
        Vec::new()
    }

    pub fn check_intra_file_clones(
        after: &str,
        added_lines: &HashSet<usize>,
    ) -> Vec<RatchetFinding> {
        let lines = py::splitlines(after, false);
        if lines.len() < 12 || added_lines.is_empty() {
            return Vec::new();
        }

        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut findings = Vec::new();
        let window = 6;

        for start in 0..=lines.len().saturating_sub(window) {
            let block: Vec<&str> = lines[start..start + window]
                .iter()
                .map(|line| line.trim())
                .filter(|line| !line.is_empty() && !line.starts_with("//") && !line.starts_with('#'))
                .collect();
            if block.len() < window {
                continue;
            }
            let key = block.join("\n");
            let line_no = start + 1;
            let Some(&first_line) = seen.get(&key) else {
                seen.insert(key, line_no);
                continue;
            };
            if added_lines.contains(&line_no) && line_no >= first_line + window {
                findings.push(RatchetFinding {
                    line: line_no,
                    rule: "loki/intra-file-clone",
                    message: format!("duplicated block matching line {first_line}"),
                });
                break;
            }
        }

        findings
    }
}

pub mod diffguard {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DiffFinding {
        pub line: usize,
        pub rule: &'static str,
        pub message: String,
    }

    pub fn check_diff(_relative: &str, _before: &str, _after: &str) -> Vec<DiffFinding> {
        Vec::new()
    }
}

pub mod deadcode {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DeadCodeFinding {
        pub line: usize,
        pub rule: &'static str,
        pub message: String,
    }

    pub fn check_dead_and_wrappers(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DeadCodeFinding> {
        Vec::new()
    }
}

pub mod datamodel {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DataModelFinding {
        pub line: usize,
        pub rule: &'static str,
        pub message: String,
    }

    pub fn check_data_clumps(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }

    pub fn check_stringly_typed_records(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }

    pub fn check_untyped_record_fields(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }

    pub fn check_loose_python_types(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }

    pub fn check_mutable_call_state(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }

    pub fn check_anonymous_dispatch_handlers(
        _relative: &str,
        _before: &str,
        _after: &str,
    ) -> Vec<DataModelFinding> {
        Vec::new()
    }
}

pub mod shape {
    pub fn check_shape_anomalies(_relative: &str, _before: &str, _after: &str) -> Vec<String> {
        Vec::new()
    }
}

pub mod fn_shape_model {
    pub fn check_fn_shape_outliers(_rel_path: &str, _text: &str) -> Vec<String> {
        Vec::new()
    }
}

pub mod squint_jepa {
    pub fn check_squint_anomalies(_rel_path: &str, _text: &str) -> Vec<String> {
        Vec::new()
    }
}

pub mod wl_hash {
    pub fn find_intra_file_clones(_rel_path: &str, _text: &str) -> Vec<String> {
        Vec::new()
    }
}
