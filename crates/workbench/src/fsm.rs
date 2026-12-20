//! Deterministic state machine extraction for Rust enums/typestates and TS/JS XState definitions.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use ultron_regex::Regex;

use crate::discover::DiscoveredFile;
use crate::model::{StateMachine, StateTransition, VerificationTier};

static RUST_ENUM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)\s*\{")
        .expect("valid rust enum regex")
});

static RUST_VARIANT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-Z][A-Za-z0-9_]*)\b").expect("valid variant regex"));

static XSTATE_MACHINE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"createMachine\s*\(").expect("valid xstate regex"));

static XSTATE_STATE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*([A-Za-z_][A-Za-z0-9_]*)\s*:\s*\{").expect("valid xstate state regex")
});

static XSTATE_TARGET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([A-Za-z_][A-Za-z0-9_]*)\s*:\s*["']([A-Za-z_][A-Za-z0-9_]*)["']"#)
        .expect("valid xstate target regex")
});

/// Extracts explicit state machines across all discovered source files.
#[must_use]
pub fn extract_state_machines(files: &[DiscoveredFile]) -> Vec<StateMachine> {
    let mut machines = Vec::new();
    for file in files {
        if file.rel_path.ends_with(".rs") {
            extract_rust_enum_fsms(file, &mut machines);
        } else if file.rel_path.ends_with(".ts")
            || file.rel_path.ends_with(".tsx")
            || file.rel_path.ends_with(".js")
        {
            extract_xstate_fsms(file, &mut machines);
        }
    }
    machines.sort_by(|left, right| {
        left.component_id
            .cmp(&right.component_id)
            .then(left.name.cmp(&right.name))
    });
    machines
}

fn is_state_enum_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("state")
        || lower.contains("status")
        || lower.contains("phase")
        || lower.contains("mode")
        || lower.contains("stage")
}

fn extract_rust_enum_fsms(file: &DiscoveredFile, out: &mut Vec<StateMachine>) {
    let lines: Vec<&str> = file.content.lines().collect();
    let mut idx = 0;

    while idx < lines.len() {
        let Some(enum_name) = match_rust_state_enum(lines[idx]) else {
            idx += 1;
            continue;
        };

        let anchor_line = (idx as i64) + 1;
        let (states, next_idx) = collect_rust_enum_variants(&lines, idx + 1);
        if states.len() >= 2 {
            let transitions = find_rust_transitions(&enum_name, &states, &lines, &file.rel_path);
            out.push(StateMachine {
                id: format!("fsm:{}:{enum_name}", file.component_id),
                component_id: file.component_id.clone(),
                name: enum_name,
                tier: VerificationTier::CodeEnforced,
                states,
                transitions,
                anchor_file: file.rel_path.clone(),
                anchor_line,
            });
        }
        idx = next_idx;
    }
}

fn match_rust_state_enum(line: &str) -> Option<String> {
    let caps = RUST_ENUM_RE.captures(line)?;
    let enum_name = caps.get(1)?.as_str();
    is_state_enum_name(enum_name).then(|| enum_name.to_string())
}

fn collect_rust_enum_variants(lines: &[&str], start: usize) -> (Vec<String>, usize) {
    let mut states = Vec::new();
    let mut cursor = start;
    let mut depth = 1i32;
    while cursor < lines.len() && depth > 0 {
        let line = lines[cursor].trim();
        if depth == 1
            && !line.starts_with("//")
            && !line.starts_with("#[")
            && !line.starts_with('}')
            && let Some(vcaps) = RUST_VARIANT_RE.captures(line)
            && let Some(variant) = vcaps.get(1)
        {
            states.push(variant.as_str().to_string());
        }
        depth += line.matches('{').count() as i32;
        depth -= line.matches('}').count() as i32;
        cursor += 1;
    }
    (states, cursor)
}

fn find_rust_transitions(
    enum_name: &str,
    states: &[String],
    lines: &[&str],
    rel_path: &str,
) -> Vec<StateTransition> {
    let mut transitions = Vec::new();
    let mut seen = BTreeSet::new();
    let state_set: BTreeSet<&str> = states.iter().map(String::as_str).collect();
    for (idx, line) in lines.iter().enumerate() {
        let Some((lhs, rhs)) = line.split_once("=>") else {
            continue;
        };
        let Some(from_state) = find_enum_variant(lhs, enum_name, &state_set) else {
            continue;
        };
        let Some(to_state) = find_enum_variant(rhs, enum_name, &state_set) else {
            continue;
        };
        let key = (from_state.clone(), to_state.clone());
        if seen.insert(key) {
            transitions.push(StateTransition {
                from: from_state,
                to: to_state,
                event: "transition".to_string(),
                guard: None,
                file: rel_path.to_string(),
                line: (idx as i64) + 1,
            });
        }
    }
    transitions
}

fn find_enum_variant(fragment: &str, enum_name: &str, states: &BTreeSet<&str>) -> Option<String> {
    for prefix in [format!("{enum_name}::"), "Self::".to_string()] {
        if let Some(pos) = fragment.find(&prefix) {
            let rest = &fragment[pos + prefix.len()..];
            let ident: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                .collect();
            if states.contains(ident.as_str()) {
                return Some(ident);
            }
        }
    }
    None
}

fn extract_xstate_fsms(file: &DiscoveredFile, out: &mut Vec<StateMachine>) {
    if !XSTATE_MACHINE_RE.is_match(&file.content) {
        return;
    }
    let lines: Vec<&str> = file.content.lines().collect();
    let mut states = BTreeSet::new();
    let mut transitions = Vec::new();
    let mut current_state: Option<String> = None;
    let mut anchor_line = 1i64;

    for (idx, line) in lines.iter().enumerate() {
        if XSTATE_MACHINE_RE.is_match(line) {
            anchor_line = (idx as i64) + 1;
        }
        if let Some(caps) = XSTATE_STATE_RE.captures(line)
            && let Some(name) = caps.get(1)
        {
            let key = name.as_str();
            if !matches!(key, "states" | "on" | "context" | "meta") {
                states.insert(key.to_string());
                current_state = Some(key.to_string());
            }
        }
        if let Some(ref from) = current_state
            && let Some(transition) = parse_xstate_transition(from, line, &file.rel_path, idx)
        {
            states.insert(transition.to.clone());
            transitions.push(transition);
        }
    }

    if !states.is_empty() {
        let filename = file.rel_path.rsplit('/').next().unwrap_or("XState");
        out.push(StateMachine {
            id: format!("fsm:{}:xstate", file.component_id),
            component_id: file.component_id.clone(),
            name: format!("{filename} Machine"),
            tier: VerificationTier::CodeEnforced,
            states: states.into_iter().collect(),
            transitions,
            anchor_file: file.rel_path.clone(),
            anchor_line,
        });
    }
}

fn parse_xstate_transition(
    from: &str,
    line: &str,
    rel_path: &str,
    line_idx: usize,
) -> Option<StateTransition> {
    let caps = XSTATE_TARGET_RE.captures(line)?;
    let event_name = caps.get(1)?.as_str();
    let target = caps.get(2)?.as_str();
    if event_name == "id" || event_name == "initial" {
        return None;
    }
    Some(StateTransition {
        from: from.to_string(),
        to: target.to_string(),
        event: event_name.to_string(),
        guard: None,
        file: rel_path.to_string(),
        line: (line_idx as i64) + 1,
    })
}
