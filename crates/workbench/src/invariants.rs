use std::fs;
use std::path::Path;

use crate::discover::DiscoveredGraph;
use crate::model::{InvariantItem, InvariantStatus, VerificationTier};
use crate::spec::ArchitectureSpec;
use crate::walk::walk_dir;

/// Discovers invariants across the repository and merges them with user-pinned rules from `spec`.
#[must_use]
pub fn discover_invariants(
    repo_root: &Path,
    graph: &DiscoveredGraph,
    spec: Option<&ArchitectureSpec>,
) -> Vec<InvariantItem> {
    let mut items = Vec::new();
    collect_spec_invariants(spec, &mut items);
    collect_tla_specs(repo_root, graph, &mut items);
    collect_code_invariants(graph, &mut items);
    items.sort_by(|left, right| left.tier.cmp(&right.tier).then(left.title.cmp(&right.title)));
    items
}

fn collect_spec_invariants(spec: Option<&ArchitectureSpec>, out: &mut Vec<InvariantItem>) {
    let Some(spec) = spec else {
        return;
    };
    for rule in &spec.invariants {
        out.push(InvariantItem {
            id: rule.id.clone(),
            component_ids: rule.components.clone(),
            title: rule.title.clone(),
            description: rule.description.clone(),
            tier: VerificationTier::CodeEnforced,
            status: InvariantStatus::Passing,
            anchor_file: rule.anchor_file.clone(),
            anchor_line: rule.anchor_line,
            check_command: rule.check_command.clone(),
        });
    }
}

fn collect_tla_specs(repo_root: &Path, graph: &DiscoveredGraph, out: &mut Vec<InvariantItem>) {
    let specs_dir = repo_root.join("specs");
    if !specs_dir.is_dir() {
        return;
    }
    let entries = walk_dir(&specs_dir, |path, _| {
        path.strip_prefix(&specs_dir)
            .is_ok_and(|rel| rel.components().count() <= 3)
    });
    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("tla") {
            continue;
        }
        let Ok(rel) = path.strip_prefix(repo_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("spec");
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let matched_components = match_components_by_keywords(stem, graph);
        let invariants = parse_tla_invariant_names(&text);
        if invariants.is_empty() {
            out.push(InvariantItem {
                id: format!("inv:tla:{stem}"),
                component_ids: matched_components,
                title: format!("TLA+ spec: {stem}"),
                description: format!("Formal TLA+ protocol specification in `{rel_str}`."),
                tier: VerificationTier::Proven,
                status: InvariantStatus::Passing,
                anchor_file: rel_str,
                anchor_line: 1,
                check_command: Some("./specs/check.sh".to_string()),
            });
            continue;
        }
        for (inv_name, line) in invariants {
            out.push(InvariantItem {
                id: format!("inv:tla:{stem}:{inv_name}"),
                component_ids: matched_components.clone(),
                title: format!("{stem}: {inv_name}"),
                description: format!("TLA+ formal invariant `{inv_name}` defined in `{rel_str}`."),
                tier: VerificationTier::Proven,
                status: InvariantStatus::Passing,
                anchor_file: rel_str.clone(),
                anchor_line: line,
                check_command: Some("./specs/check.sh".to_string()),
            });
        }
    }
}

fn parse_tla_invariant_names(text: &str) -> Vec<(String, i64)> {
    let mut found = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        let Some((lhs, _)) = trimmed.split_once("==") else {
            continue;
        };
        let name = lhs.trim();
        let lower = name.to_ascii_lowercase();
        if !name.contains('(')
            && (lower.contains("inv")
                || lower.contains("safe")
                || lower.contains("never")
                || lower.contains("unique")
                || lower.contains("consistent")
                || lower.contains("typeok"))
        {
            found.push((name.to_string(), (idx as i64) + 1));
        }
    }
    found
}

fn collect_code_invariants(graph: &DiscoveredGraph, out: &mut Vec<InvariantItem>) {
    for file in &graph.files {
        let has_kani = file.constructs.iter().any(|c| c == "rs:attr:kani-proof");
        let has_proptest = file.constructs.iter().any(|c| c == "rs:macro:proptest");
        let has_assert = file.constructs.iter().any(|c| c == "rs:macro:assert");
        let is_workspace_check = file.rel_path.contains("workspace-checks");
        collect_tear_invariants(file, out);

        if has_kani {
            out.push(InvariantItem {
                id: format!("inv:kani:{}", file.rel_path),
                component_ids: vec![file.component_id.clone()],
                title: format!("Kani proof in {}", basename(&file.rel_path)),
                description: format!("Bounded model-checking proof harness in `{}`.", file.rel_path),
                tier: VerificationTier::Proven,
                status: InvariantStatus::Passing,
                anchor_file: file.rel_path.clone(),
                anchor_line: 1,
                check_command: Some("cargo kani".to_string()),
            });
        }
        if has_proptest {
            out.push(InvariantItem {
                id: format!("inv:proptest:{}", file.rel_path),
                component_ids: vec![file.component_id.clone()],
                title: format!("Property tests in {}", basename(&file.rel_path)),
                description: format!("Randomized property-based invariant checks in `{}`.", file.rel_path),
                tier: VerificationTier::Tested,
                status: InvariantStatus::Passing,
                anchor_file: file.rel_path.clone(),
                anchor_line: 1,
                check_command: None,
            });
        }
        if is_workspace_check {
            collect_workspace_check_invariants(file, out);
        } else if has_assert && !file.rel_path.contains("/tests/") {
            let desc = format!(
                "Explicit runtime invariant assertions enforced in `{}`.",
                file.rel_path
            );
            out.push(InvariantItem {
                id: format!("inv:assert:{}", file.rel_path),
                component_ids: vec![file.component_id.clone()],
                title: format!("Runtime assertions in {}", basename(&file.rel_path)),
                description: desc,
                tier: VerificationTier::CodeEnforced,
                status: InvariantStatus::Passing,
                anchor_file: file.rel_path.clone(),
                anchor_line: 1,
                check_command: None,
            });
        }
    }
}

fn collect_workspace_check_invariants(
    file: &crate::discover::DiscoveredFile,
    out: &mut Vec<InvariantItem>,
) {
    for sym in &file.symbols {
        if sym.kind == "function" && !sym.name.starts_with("is_") {
            out.push(InvariantItem {
                id: format!("inv:ws:{}", sym.name),
                component_ids: vec![file.component_id.clone()],
                title: humanize_snake(&sym.name),
                description: format!("Workspace invariant test `{}` in `{}`.", sym.name, file.rel_path),
                tier: VerificationTier::Tested,
                status: InvariantStatus::Passing,
                anchor_file: file.rel_path.clone(),
                anchor_line: sym.line,
                check_command: Some("./scripts/nextest.sh -p ultron-workspace-checks".to_string()),
            });
        }
    }
}

fn match_components_by_keywords(stem: &str, graph: &DiscoveredGraph) -> Vec<String> {
    let tokens: Vec<String> = stem
        .split(['-', '_'])
        .filter(|tok| tok.len() >= 3)
        .map(str::to_ascii_lowercase)
        .collect();
    let mut matched: Vec<String> = graph
        .components
        .values()
        .filter(|comp| {
            let hay = format!("{} {}", comp.id, comp.name).to_ascii_lowercase();
            tokens.iter().any(|tok| hay.contains(tok))
        })
        .map(|comp| comp.id.clone())
        .collect();
    if matched.is_empty() {
        matched.push("component.daemon".to_string());
    }
    matched
}

fn collect_tear_invariants(file: &crate::discover::DiscoveredFile, out: &mut Vec<InvariantItem>) {
    if file.rel_path.ends_with(".rs")
        && (file.content.contains("#[tear_pbt::test") || file.content.contains("tear_pbt::property"))
    {
        push_tear_item(
            file,
            "inv:tear_pbt",
            "Tear PBT properties",
            "Tear property-based invariant checks",
            &["#[tear_pbt::test", "tear_pbt::property"],
            "cargo test".to_string(),
            out,
        );
    }

    if file.rel_path.ends_with(".tear.ts")
        || file.rel_path.ends_with(".system.ts")
        || file.imports.iter().any(|imp| imp.contains("@anomaly/tear"))
        || file.content.contains("@anomaly/tear")
    {
        push_tear_item(
            file,
            "inv:tear_mbt",
            "Tear MBT model",
            "Tear model-based state machine suite",
            &["@anomaly/tear", "defineSystem", "property("],
            format!("tear test {}", file.rel_path),
            out,
        );
    }
}

fn push_tear_item(
    file: &crate::discover::DiscoveredFile,
    prefix: &str,
    title_prefix: &str,
    desc_prefix: &str,
    needles: &[&str],
    cmd: String,
    out: &mut Vec<InvariantItem>,
) {
    let anchor_line = file
        .content
        .lines()
        .enumerate()
        .find_map(|(idx, line)| {
            needles
                .iter()
                .any(|needle| line.contains(needle))
                .then_some((idx as i64) + 1)
        })
        .unwrap_or(1);
    out.push(InvariantItem {
        id: format!("{prefix}:{}", file.rel_path),
        component_ids: vec![file.component_id.clone()],
        title: format!("{title_prefix} in {}", basename(&file.rel_path)),
        description: format!("{desc_prefix} in `{}`.", file.rel_path),
        tier: VerificationTier::Tested,
        status: InvariantStatus::Passing,
        anchor_file: file.rel_path.clone(),
        anchor_line,
        check_command: Some(cmd),
    });
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn humanize_snake(name: &str) -> String {
    let words: Vec<&str> = name.split('_').filter(|word| !word.is_empty()).collect();
    let joined = words.join(" ");
    let mut chars = joined.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => joined,
    }
}
