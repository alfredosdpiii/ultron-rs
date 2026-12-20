use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use knowledge::extract::{Extractor, language, vendored};
use ultron_regex::Regex;

use crate::model::Provenance;
use crate::review::git::{RawChangedFile, read_file_at_rev, read_file_unified_hunks};
use crate::review::stories::{infer_component_id, is_test_path};
use crate::review::types::{
    DeltaKind, DiffHunk, DiffLine, DiffLineKind, EffectDelta, ReviewFileDiff, ReviewSymbolChange,
    TraceDirection, TraceEdge,
};
use crate::spec::ArchitectureSpec;
use crate::walk::walk_dir;

const MAX_SCAN_SOURCE_FILES: usize = 1500;
const MAX_TRACE_EDGES: usize = 60;

static SQL_WRITE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:INSERT\s+INTO|UPDATE|DELETE\s+FROM|CREATE\s+TABLE)\s+([a-zA-Z0-9_]+)").ok()
});
static FETCH_URL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r#"(?:fetch|axios\.(?:get|post|put|patch|delete)|apiMutation)\s*\(\s*['"`]([^'"`]+)['"`]"#,
    )
    .ok()
});
static CALL_SITE_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]{2,})\s*\(").ok());

#[derive(Clone, Debug)]
struct ParsedSym {
    name: String,
    kind: String,
    line: i64,
    end_line: i64,
    signature: String,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RawEffect {
    category: String,
    target: String,
    line: i64,
    snippet: String,
}

/// Analyzes one changed file at `base_sha..head_sha` into hunks, precise changed symbols, and effect deltas.
pub fn analyze_file_diff(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    file: &RawChangedFile,
    spec: Option<&ArchitectureSpec>,
) -> ReviewFileDiff {
    let component_id = infer_component_id(&file.path, spec);
    if file.is_binary {
        return empty_file_diff(file, component_id, true);
    }
    let (mut hunks, truncated) = read_file_unified_hunks(
        repo_root,
        base_sha,
        head_sha,
        &file.path,
        file.old_path.as_deref(),
    );
    let (base_text, head_text) = load_base_and_head_text(repo_root, base_sha, head_sha, file);
    let changed_symbols =
        extract_changed_symbols(&file.path, &component_id, &base_text, &head_text, &mut hunks);
    let effect_deltas =
        compute_effect_and_failure_deltas(&file.path, &base_text, &head_text, &hunks);
    let mut diff = empty_file_diff(file, component_id, false);
    diff.truncated = truncated;
    diff.changed_symbols = changed_symbols;
    diff.hunks = hunks;
    diff.effect_deltas = effect_deltas;
    diff
}

fn empty_file_diff(file: &RawChangedFile, component_id: String, is_binary: bool) -> ReviewFileDiff {
    ReviewFileDiff {
        path: file.path.clone(),
        old_path: file.old_path.clone(),
        status: file.status.clone(),
        additions: file.additions,
        deletions: file.deletions,
        is_binary,
        truncated: false,
        worktree_state: file.worktree_state,
        component_id,
        changed_symbols: Vec::new(),
        hunks: Vec::new(),
        effect_deltas: Vec::new(),
    }
}

fn load_base_and_head_text(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    file: &RawChangedFile,
) -> (String, String) {
    let base_path = file.old_path.as_deref().unwrap_or(&file.path);
    let base = if file.status == "A" {
        String::new()
    } else {
        read_file_at_rev(repo_root, base_sha, base_path).unwrap_or_default()
    };
    let head = if file.status == "D" {
        String::new()
    } else {
        read_file_at_rev(repo_root, head_sha, &file.path).unwrap_or_default()
    };
    (base, head)
}

fn parse_symbols(rel_path: &str, text: &str) -> Vec<ParsedSym> {
    if text.is_empty() {
        return Vec::new();
    }
    let Some(lang) = language(rel_path) else {
        return Vec::new();
    };
    let Ok(mut extractor) = Extractor::new() else {
        return Vec::new();
    };
    let extracted = extractor.extract(lang, text);
    let lines: Vec<&str> = text.lines().collect();
    extracted
        .symbols
        .into_iter()
        .map(|sym| {
            let sig = lines
                .get(sym.line.saturating_sub(1) as usize)
                .map_or_else(String::new, |l| l.trim().to_string());
            ParsedSym {
                name: sym.name,
                kind: sym.kind.as_str().to_string(),
                line: sym.line,
                end_line: sym.end_line.max(sym.line),
                signature: sig,
            }
        })
        .collect()
}

fn collect_changed_line_sets(hunks: &[DiffHunk]) -> (BTreeMap<i64, usize>, BTreeMap<i64, usize>) {
    let mut old_lines = BTreeMap::new();
    let mut new_lines = BTreeMap::new();
    for hunk in hunks {
        for dl in &hunk.lines {
            if dl.kind == DiffLineKind::Del
                && let Some(ln) = dl.old_line
            {
                old_lines.insert(ln, hunk.index);
            }
            if dl.kind == DiffLineKind::Add
                && let Some(ln) = dl.new_line
            {
                new_lines.insert(ln, hunk.index);
            }
        }
    }
    (old_lines, new_lines)
}

struct SymbolDiffInput<'a> {
    rel_path: &'a str,
    component_id: &'a str,
    old_changed: BTreeMap<i64, usize>,
    new_changed: BTreeMap<i64, usize>,
}

fn extract_changed_symbols(
    rel_path: &str,
    component_id: &str,
    base_text: &str,
    head_text: &str,
    hunks: &mut [DiffHunk],
) -> Vec<ReviewSymbolChange> {
    let base_syms = parse_symbols(rel_path, base_text);
    let head_syms = parse_symbols(rel_path, head_text);
    let (old_changed, new_changed) = collect_changed_line_sets(hunks);
    let ctx = SymbolDiffInput {
        rel_path,
        component_id,
        old_changed,
        new_changed,
    };
    let mut out = collect_head_symbol_changes(&ctx, &base_syms, &head_syms, hunks);
    out.extend(collect_removed_symbol_changes(
        &ctx,
        &base_syms,
        &head_syms,
        hunks,
    ));
    out
}

fn collect_head_symbol_changes(
    ctx: &SymbolDiffInput<'_>,
    base_syms: &[ParsedSym],
    head_syms: &[ParsedSym],
    hunks: &mut [DiffHunk],
) -> Vec<ReviewSymbolChange> {
    let base_map: BTreeMap<&str, &ParsedSym> =
        base_syms.iter().map(|s| (s.name.as_str(), s)).collect();
    let mut out = Vec::new();
    for sym in head_syms {
        let prev = base_map.get(sym.name.as_str()).copied();
        let hit_hunks = intersecting_hunks(sym, prev, &ctx.old_changed, &ctx.new_changed);
        if hit_hunks.is_empty() {
            continue;
        }
        annotate_hunks(hunks, &hit_hunks, &sym.name);
        out.push(ReviewSymbolChange {
            id: format!("sym:{}:{}", ctx.rel_path, sym.name),
            name: sym.name.clone(),
            kind: sym.kind.clone(),
            file: ctx.rel_path.to_string(),
            line: sym.line,
            end_line: sym.end_line,
            change_kind: if prev.is_some() {
                DeltaKind::Modified
            } else {
                DeltaKind::Added
            },
            before_signature: prev.map(|s| s.signature.clone()),
            after_signature: Some(sym.signature.clone()),
            hunk_indices: hit_hunks,
            component_id: ctx.component_id.to_string(),
        });
    }
    out
}

fn collect_removed_symbol_changes(
    ctx: &SymbolDiffInput<'_>,
    base_syms: &[ParsedSym],
    head_syms: &[ParsedSym],
    hunks: &mut [DiffHunk],
) -> Vec<ReviewSymbolChange> {
    let head_names: BTreeSet<&str> = head_syms.iter().map(|s| s.name.as_str()).collect();
    let mut out = Vec::new();
    for sym in base_syms {
        if head_names.contains(sym.name.as_str()) {
            continue;
        }
        let hit_hunks: Vec<usize> = ctx
            .old_changed
            .range(sym.line..=sym.end_line)
            .map(|(_, &idx)| idx)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if hit_hunks.is_empty() {
            continue;
        }
        annotate_hunks(hunks, &hit_hunks, &sym.name);
        out.push(ReviewSymbolChange {
            id: format!("sym:{}:{}", ctx.rel_path, sym.name),
            name: sym.name.clone(),
            kind: sym.kind.clone(),
            file: ctx.rel_path.to_string(),
            line: sym.line,
            end_line: sym.end_line,
            change_kind: DeltaKind::Removed,
            before_signature: Some(sym.signature.clone()),
            after_signature: None,
            hunk_indices: hit_hunks,
            component_id: ctx.component_id.to_string(),
        });
    }
    out
}

fn intersecting_hunks(
    sym: &ParsedSym,
    prev: Option<&ParsedSym>,
    old_changed: &BTreeMap<i64, usize>,
    new_changed: &BTreeMap<i64, usize>,
) -> Vec<usize> {
    let mut hits: BTreeSet<usize> = new_changed
        .range(sym.line..=sym.end_line)
        .map(|(_, &i)| i)
        .collect();
    if let Some(old_sym) = prev {
        for (_, &idx) in old_changed.range(old_sym.line..=old_sym.end_line) {
            hits.insert(idx);
        }
    }
    hits.into_iter().collect()
}

fn annotate_hunks(hunks: &mut [DiffHunk], indices: &[usize], sym_name: &str) {
    for &idx in indices {
        if let Some(hunk) = hunks.get_mut(idx)
            && !hunk.symbol_names.iter().any(|s| s == sym_name)
        {
            hunk.symbol_names.push(sym_name.to_string());
        }
    }
}

fn scan_side_effects(text: &str) -> Vec<RawEffect> {
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        if let Some((category, target)) = classify_effect_line(trimmed) {
            out.push(RawEffect {
                category: category.to_string(),
                target,
                line: (idx as i64) + 1,
                snippet: trimmed.chars().take(120).collect(),
            });
        }
    }
    out
}

const STATIC_EFFECT_PATTERNS: &[(&str, &str, &str)] = &[
    ("fetch(", "http_call", "http_request"),
    ("reqwest::", "http_call", "http_request"),
    ("http::Request", "http_call", "http_request"),
    ("Repo.insert", "db_write", "Repo"),
    ("Repo.update", "db_write", "Repo"),
    ("Repo.delete", "db_write", "Repo"),
    ("std::fs::write", "fs_write", "storage_write"),
    ("fs.writeFile", "fs_write", "storage_write"),
    ("localStorage.setItem", "fs_write", "storage_write"),
    ("requireAuth", "auth_guard", "guard_check"),
    ("pipe_through", "auth_guard", "guard_check"),
    ("with_tenant", "auth_guard", "guard_check"),
];

fn classify_effect_line(trimmed: &str) -> Option<(&'static str, String)> {
    if let Some(target) = FETCH_URL_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
        .and_then(|c| c.get(1))
    {
        return Some(("http_call", target.as_str().to_string()));
    }
    if let Some(target) = SQL_WRITE_RE
        .as_ref()
        .and_then(|re| re.captures(trimmed))
        .and_then(|c| c.get(1))
    {
        return Some(("db_write", target.as_str().to_string()));
    }
    for &(needle, category, target) in STATIC_EFFECT_PATTERNS {
        if trimmed.contains(needle) {
            return Some((category, target.to_string()));
        }
    }
    None
}

fn compute_effect_and_failure_deltas(
    rel_path: &str,
    base_text: &str,
    head_text: &str,
    hunks: &[DiffHunk],
) -> Vec<EffectDelta> {
    let base_effects = scan_side_effects(base_text);
    let head_effects = scan_side_effects(head_text);
    let mut deltas =
        collect_effect_side_deltas(rel_path, &head_effects, &base_effects, DeltaKind::Added);
    deltas.extend(collect_effect_side_deltas(
        rel_path,
        &base_effects,
        &head_effects,
        DeltaKind::Removed,
    ));
    for hunk in hunks {
        for dl in &hunk.lines {
            if let Some(delta) = failure_delta_for_line(rel_path, hunk, dl) {
                deltas.push(delta);
            }
        }
    }
    deltas.truncate(40);
    deltas
}

fn count_effect_keys(effects: &[RawEffect]) -> BTreeMap<(&str, &str), usize> {
    let mut counts = BTreeMap::new();
    for eff in effects {
        *counts
            .entry((eff.category.as_str(), eff.target.as_str()))
            .or_default() += 1;
    }
    counts
}

fn collect_effect_side_deltas(
    rel_path: &str,
    primary: &[RawEffect],
    other: &[RawEffect],
    kind: DeltaKind,
) -> Vec<EffectDelta> {
    let other_counts = count_effect_keys(other);
    let mut remaining = count_effect_keys(primary);
    for (key, other_n) in other_counts {
        if let Some(val) = remaining.get_mut(&key) {
            *val = val.saturating_sub(other_n);
        }
    }
    let mut out = Vec::new();
    for eff in primary {
        let key = (eff.category.as_str(), eff.target.as_str());
        let Some(left) = remaining.get_mut(&key) else {
            continue;
        };
        if *left == 0 {
            continue;
        }
        *left -= 1;
        out.push(EffectDelta {
            category: eff.category.clone(),
            change_kind: kind,
            target: eff.target.clone(),
            file: rel_path.to_string(),
            line: eff.line,
            before_snippet: (kind == DeltaKind::Removed).then(|| eff.snippet.clone()),
            after_snippet: (kind == DeltaKind::Added).then(|| eff.snippet.clone()),
            provenance: Provenance::Resolved,
        });
    }
    out
}

fn failure_delta_for_line(rel_path: &str, hunk: &DiffHunk, dl: &DiffLine) -> Option<EffectDelta> {
    if dl.kind == DiffLineKind::Context {
        return None;
    }
    let trimmed = dl.text.trim();
    if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
        return None;
    }
    let label = classify_failure_line(trimmed)?;
    let snippet: String = trimmed.chars().take(120).collect();
    let is_add = dl.kind == DiffLineKind::Add;
    Some(EffectDelta {
        category: "failure_path".to_string(),
        change_kind: if is_add {
            DeltaKind::Added
        } else {
            DeltaKind::Removed
        },
        target: label.to_string(),
        file: rel_path.to_string(),
        line: if is_add {
            dl.new_line.unwrap_or(hunk.new_start)
        } else {
            dl.old_line.unwrap_or(hunk.old_start)
        },
        before_snippet: (!is_add).then(|| snippet.clone()),
        after_snippet: is_add.then_some(snippet),
        provenance: Provenance::Resolved,
    })
}

fn classify_failure_line(trimmed: &str) -> Option<&'static str> {
    if trimmed.contains("throw ") || trimmed.contains("raise ") {
        return Some("throws_error");
    }
    if trimmed.starts_with("catch") || trimmed.contains("} catch") {
        return Some("catch_handler");
    }
    if trimmed.contains("return Err(") || trimmed.contains("Err(") {
        return Some("returns_err");
    }
    if trimmed.contains(".unwrap(") || trimmed.contains(".expect(") || trimmed.contains("panic!(") {
        return Some("panic_path");
    }
    if trimmed.contains("!res.ok") || trimmed.contains("!response.ok") {
        return Some("http_error_check");
    }
    None
}

/// Finds callers in the repository referencing `changed_symbols` plus callees invoked inside the diff.
pub fn extract_trace_edges(
    repo_root: &Path,
    story_files: &[String],
    changed_symbols: &[ReviewSymbolChange],
    file_diffs: &[ReviewFileDiff],
    spec: Option<&ArchitectureSpec>,
) -> Vec<TraceEdge> {
    let mut edges = Vec::new();
    let sym_lookup: BTreeMap<&str, &ReviewSymbolChange> = changed_symbols
        .iter()
        .filter(|s| s.name.len() >= 3)
        .map(|s| (s.name.as_str(), s))
        .collect();
    if !sym_lookup.is_empty() {
        let story_set: BTreeSet<&str> = story_files.iter().map(String::as_str).collect();
        scan_repo_callers(repo_root, &story_set, &sym_lookup, spec, &mut edges);
    }
    extract_story_callees(file_diffs, &sym_lookup, &mut edges);
    dedup_and_truncate_edges(edges)
}

fn scan_repo_callers(
    repo_root: &Path,
    story_set: &BTreeSet<&str>,
    sym_lookup: &BTreeMap<&str, &ReviewSymbolChange>,
    spec: Option<&ArchitectureSpec>,
    edges: &mut Vec<TraceEdge>,
) {
    let mut scanned = 0usize;
    let entries = walk_dir(repo_root, |path, _is_dir| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        !should_skip_entry(name)
    });
    for entry in entries {
        if !entry.is_file() || scanned >= MAX_SCAN_SOURCE_FILES || edges.len() >= MAX_TRACE_EDGES {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if is_test_path(&rel_str) || vendored(&rel_str) || language(&rel_str).is_none() {
            continue;
        }
        scanned += 1;
        let Ok(content) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let comp_from = infer_component_id(&rel_str, spec);
        scan_caller_file(&rel_str, &content, &comp_from, story_set, sym_lookup, edges);
    }
}

fn scan_caller_file(
    rel_str: &str,
    content: &str,
    comp_from: &str,
    story_set: &BTreeSet<&str>,
    sym_lookup: &BTreeMap<&str, &ReviewSymbolChange>,
    edges: &mut Vec<TraceEdge>,
) {
    let Some(re) = CALL_SITE_RE.as_ref() else {
        return;
    };
    let lower_body = content.to_ascii_lowercase();
    let in_story = story_set.contains(rel_str);
    for (idx, line) in content.lines().enumerate() {
        if edges.len() >= MAX_TRACE_EDGES {
            return;
        }
        let trimmed = line.trim();
        if trimmed.starts_with("import ")
            || trimmed.starts_with("export ")
            || trimmed.starts_with("fn ")
        {
            continue;
        }
        for caps in re.captures_iter(line) {
            let Some(target) = caps
                .get(1)
                .and_then(|m| sym_lookup.get(m.as_str()))
                .copied()
            else {
                continue;
            };
            if target.file == rel_str {
                continue;
            }
            let edge = build_caller_edge(
                rel_str,
                (idx as i64) + 1,
                comp_from,
                &lower_body,
                in_story,
                target,
            );
            edges.push(edge);
        }
    }
}

fn build_caller_edge(
    rel_str: &str,
    line_no: i64,
    comp_from: &str,
    lower_body: &str,
    in_story: bool,
    target: &ReviewSymbolChange,
) -> TraceEdge {
    let stem = Path::new(&target.file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let has_import = stem.len() >= 3 && lower_body.contains(&stem);
    let source_detail = if has_import {
        format!("Imports `{stem}` and calls `{}`", target.name)
    } else if in_story {
        format!("Same-story reference to `{}`", target.name)
    } else {
        format!("Call-site match for `{}`", target.name)
    };
    TraceEdge {
        direction: TraceDirection::Caller,
        source_symbol: file_label(rel_str),
        source_file: rel_str.to_string(),
        source_line: line_no,
        target_symbol: target.name.clone(),
        target_file: target.file.clone(),
        target_line: target.line,
        component_from: comp_from.to_string(),
        component_to: target.component_id.clone(),
        provenance: if has_import {
            Provenance::Resolved
        } else {
            Provenance::Heuristic
        },
        source_detail,
    }
}

fn extract_story_callees(
    file_diffs: &[ReviewFileDiff],
    sym_lookup: &BTreeMap<&str, &ReviewSymbolChange>,
    edges: &mut Vec<TraceEdge>,
) {
    let Some(re) = CALL_SITE_RE.as_ref() else {
        return;
    };
    for diff in file_diffs {
        for hunk in &diff.hunks {
            extract_hunk_callees(re, diff, hunk, sym_lookup, edges);
        }
    }
}

fn extract_hunk_callees(
    re: &Regex,
    diff: &ReviewFileDiff,
    hunk: &DiffHunk,
    sym_lookup: &BTreeMap<&str, &ReviewSymbolChange>,
    edges: &mut Vec<TraceEdge>,
) {
    let caller = hunk
        .symbol_names
        .first()
        .cloned()
        .unwrap_or_else(|| file_label(&diff.path));
    let added_lines = hunk.lines.iter().filter(|dl| dl.kind == DiffLineKind::Add);

    for dl in added_lines {
        collect_line_callees(
            re,
            diff,
            &caller,
            dl.new_line.unwrap_or(hunk.new_start),
            &dl.text,
            sym_lookup,
            edges,
        );
    }
}

fn collect_line_callees(
    re: &Regex,
    diff: &ReviewFileDiff,
    caller: &str,
    line_no: i64,
    text: &str,
    sym_lookup: &BTreeMap<&str, &ReviewSymbolChange>,
    edges: &mut Vec<TraceEdge>,
) {
    for caps in re.captures_iter(text) {
        let Some(target) = caps
            .get(1)
            .and_then(|m| sym_lookup.get(m.as_str()))
            .copied()
        else {
            continue;
        };
        if target.file == diff.path && target.name == caller {
            continue;
        }
        edges.push(TraceEdge {
            direction: TraceDirection::Callee,
            source_symbol: caller.to_string(),
            source_file: diff.path.clone(),
            source_line: line_no,
            target_symbol: target.name.clone(),
            target_file: target.file.clone(),
            target_line: target.line,
            component_from: diff.component_id.clone(),
            component_to: target.component_id.clone(),
            provenance: Provenance::Resolved,
            source_detail: format!("Added call to `{}` inside diff hunk", target.name),
        });
    }
}

fn dedup_and_truncate_edges(edges: Vec<TraceEdge>) -> Vec<TraceEdge> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for edge in edges {
        let key = (
            edge.source_file.clone(),
            edge.target_file.clone(),
            edge.target_symbol.clone(),
            edge.direction as u8,
        );
        if seen.insert(key) {
            out.push(edge);
        }
        if out.len() >= MAX_TRACE_EDGES {
            break;
        }
    }
    out
}

fn file_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(path)
        .to_string()
}

/// Shared directory skip predicate for bounded repo walks.
pub fn should_skip_entry(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "node_modules"
            | "target"
            | "dist"
            | "build"
            | ".next"
            | ".venv"
            | "__pycache__"
            | ".ael"
            | ".ultron"
            | ".loki"
    )
}
