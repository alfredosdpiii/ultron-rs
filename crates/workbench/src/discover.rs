//! Zero-config codebase discovery: components, layers, imports, symbols, and static overlays.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use knowledge::extract::{Extractor, language, vendored};
use ultron_hash::sha256;

use crate::model::{
    ArchLayer, CrossFunctionEdge, Error, FlowStep, FunctionEdge, OverlayEntry, OverlayKind, Provenance,
    SymbolEntry,
};
use crate::spec::{ArchitectureSpec, ComponentRule};
use crate::toml_parse::parse_toml;
use crate::walk::walk_dir;

const MAX_FILE_BYTES: u64 = 512 * 1024;

/// Raw discovered file data before Reflexion rule application.
#[derive(Clone, Debug)]
pub struct DiscoveredFile {
    pub rel_path: String,
    pub component_id: String,
    pub blob_sha: String,
    pub content: String,
    pub symbols: Vec<SymbolEntry>,
    pub imports: Vec<String>,
    pub constructs: Vec<String>,
}

/// Raw discovered graph for a repository working tree or Git revision.
#[derive(Clone, Debug)]
pub struct DiscoveredGraph {
    pub components: BTreeMap<String, DiscoveredComponent>,
    pub files: Vec<DiscoveredFile>,
    /// Directed dependency edges `(source_component_id, target_component_id) -> evidence_files`.
    pub raw_edges: BTreeMap<(String, String), BTreeSet<String>>,
    pub cross_function_edges: Vec<CrossFunctionEdge>,
    pub static_overlays: Vec<OverlayEntry>,
}

/// Discovered component metadata before Reflexion rules are applied.
#[derive(Clone, Debug)]
pub struct DiscoveredComponent {
    pub id: String,
    pub name: String,
    pub layer: ArchLayer,
    pub description: String,
    pub root_path: String,
    pub file_paths: Vec<String>,
    pub symbols: Vec<SymbolEntry>,
    pub function_edges: Vec<FunctionEdge>,
}

/// Walks `repo_root` and extracts components, symbols, inter-component dependencies, and static overlays.
pub fn discover_working_tree(
    repo_root: &Path,
    existing_spec: Option<&ArchitectureSpec>,
) -> Result<DiscoveredGraph, Error> {
    let mut extractor = Extractor::new().map_err(Error)?;
    let mut components = seed_components(repo_root, existing_spec);
    let mut alias_to_component = build_alias_map(repo_root, &components);
    let mut files = Vec::new();
    let mut raw_edges: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut cross_function_edges = Vec::new();
    let mut static_overlays = Vec::new();

    let entries = walk_dir(repo_root, |path, _| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        !is_skipped_dir(name)
    });

    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let rel_path = rel.to_string_lossy().replace('\\', "/");
        if vendored(&rel_path) {
            continue;
        }
        let Some(lang) = language(&rel_path) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(content) = fs::read_to_string(entry.path()) else {
            continue;
        };

        let component_id = resolve_component_for_path(
            &rel_path,
            existing_spec,
            &mut components,
            &mut alias_to_component,
        );
        let blob_sha = short_sha256(content.as_bytes());
        let extracted = extractor.extract(lang, &content);

        let symbols: Vec<SymbolEntry> = extracted
            .symbols
            .into_iter()
            .map(|sym| SymbolEntry {
                id: format!("{rel_path}::{}", sym.name),
                name: sym.name,
                kind: sym.kind,
                file: rel_path.clone(),
                line: sym.line,
                end_line: sym.end_line,
                parent: sym.parent,
                blob_sha: blob_sha.clone(),
            })
            .collect();

        let imports: Vec<String> = extracted.imports.into_iter().map(|imp| imp.module).collect();
        let constructs: Vec<String> = extracted.constructs.into_iter().map(|con| con.kind).collect();
        let raw_calls = extracted.calls;

        record_import_edges(
            &component_id,
            &rel_path,
            &imports,
            &alias_to_component,
            &mut raw_edges,
        );

        collect_static_overlays(
            &component_id,
            &rel_path,
            &blob_sha,
            &content,
            &symbols,
            &mut static_overlays,
        );

        if let Some(comp) = components.get_mut(&component_id) {
            comp.file_paths.push(rel_path.clone());
            comp.symbols.extend(symbols.clone());
            append_file_call_edges(&rel_path, &symbols, &raw_calls, &mut comp.function_edges);
        }

        files.push(DiscoveredFile {
            rel_path,
            component_id,
            blob_sha,
            content,
            symbols,
            imports,
            constructs,
        });
    }

    collect_cargo_manifest_edges(repo_root, &components, &alias_to_component, &mut raw_edges);
    crate::actions::link_actions_and_screenshots(
        repo_root,
        &components,
        &files,
        &mut raw_edges,
        &mut static_overlays,
        &mut cross_function_edges,
    );
    for comp in components.values_mut() {
        comp.file_paths.sort();
        comp.file_paths.dedup();
    }

    Ok(DiscoveredGraph {
        components,
        files,
        raw_edges,
        cross_function_edges,
        static_overlays,
    })
}

/// Converts a discovered graph into an initial editable [`ArchitectureSpec`] for `.ultron/architecture.toml`.
#[must_use]
pub fn bootstrap_spec(graph: &DiscoveredGraph) -> ArchitectureSpec {
    let mut cross_cutting = Vec::new();
    let mut components = Vec::new();
    for comp in graph.components.values() {
        if comp.file_paths.is_empty() {
            continue;
        }
        if comp.layer == ArchLayer::CrossCutting {
            cross_cutting.push(comp.id.clone());
        }
        let uses: Vec<String> = graph
            .raw_edges
            .keys()
            .filter(|(src, _)| src == &comp.id)
            .map(|(_, dst)| dst.clone())
            .collect();
        let is_single_file = comp.file_paths.len() == 1 && comp.file_paths[0] == comp.root_path;
        let path_glob = if is_single_file {
            comp.root_path.clone()
        } else {
            format!("{}/**", comp.root_path.trim_end_matches('/'))
        };
        components.push(ComponentRule {
            id: comp.id.clone(),
            name: comp.name.clone(),
            layer: comp.layer,
            description: comp.description.clone(),
            paths: vec![path_glob],
            uses,
            forbids: Vec::new(),
        });
    }
    ArchitectureSpec {
        version: 1,
        strict_boundaries: false,
        cross_cutting,
        components,
        invariants: Vec::new(),
    }
}

fn seed_components(
    repo_root: &Path,
    existing_spec: Option<&ArchitectureSpec>,
) -> BTreeMap<String, DiscoveredComponent> {
    let mut out = BTreeMap::new();
    if let Some(spec) = existing_spec {
        seed_from_spec(spec, &mut out);
    }

    for folder in ["crates", "packages", "apps", "services"] {
        seed_from_workspace_dir(repo_root, folder, &mut out);
    }
    out
}

fn seed_from_spec(
    spec: &ArchitectureSpec,
    out: &mut BTreeMap<String, DiscoveredComponent>,
) {
    for rule in &spec.components {
        let root_path = rule
            .paths
            .first()
            .map_or_else(
                || rule.id.clone(),
                |glob| glob.trim_end_matches("/**").to_string(),
            );
        let comp = DiscoveredComponent {
            id: rule.id.clone(),
            name: rule.name.clone(),
            layer: rule.layer,
            description: rule.description.clone(),
            root_path,
            file_paths: Vec::new(),
            symbols: Vec::new(),
            function_edges: Vec::new(),
        };
        out.insert(rule.id.clone(), comp);
    }
}

fn seed_from_workspace_dir(
    repo_root: &Path,
    folder: &str,
    out: &mut BTreeMap<String, DiscoveredComponent>,
) {
    let dir = repo_root.join(folder);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let id = format!("component.{}", sanitize_id(&dir_name));
        if out.contains_key(&id) {
            continue;
        }
        let root_path = format!("{folder}/{dir_name}");
        let description = read_component_description(&entry.path())
            .unwrap_or_else(|| format!("Auto-discovered component rooted at `{root_path}`."));
        let comp = DiscoveredComponent {
            id: id.clone(),
            name: humanize_name(&dir_name),
            layer: classify_layer(&dir_name, &root_path),
            description,
            root_path,
            file_paths: Vec::new(),
            symbols: Vec::new(),
            function_edges: Vec::new(),
        };
        out.insert(id, comp);
    }
}

fn record_import_edges(
    component_id: &str,
    rel_path: &str,
    imports: &[String],
    aliases: &BTreeMap<String, String>,
    raw_edges: &mut BTreeMap<(String, String), BTreeSet<String>>,
) {
    for module in imports {
        let Some(target) = resolve_import_target(component_id, rel_path, module, aliases) else {
            continue;
        };
        if target == component_id {
            continue;
        }
        raw_edges
            .entry((component_id.to_string(), target))
            .or_default()
            .insert(rel_path.to_string());
    }
}

fn build_alias_map(
    repo_root: &Path,
    components: &BTreeMap<String, DiscoveredComponent>,
) -> BTreeMap<String, String> {
    let mut aliases = BTreeMap::new();
    for comp in components.values() {
        let folder_name = comp.root_path.rsplit('/').next().unwrap_or(&comp.root_path);
        aliases.insert(folder_name.to_string(), comp.id.clone());
        aliases.insert(folder_name.replace('-', "_"), comp.id.clone());
        let cargo_toml = repo_root.join(&comp.root_path).join("Cargo.toml");
        if let Ok(text) = fs::read_to_string(&cargo_toml)
            && let Ok(parsed) = parse_toml(&text)
        {
            if let Some(pkg) = parsed
                .get("package")
                .and_then(|pkg| pkg.get("name"))
                .and_then(|name| name.as_str())
            {
                aliases.insert(pkg.to_string(), comp.id.clone());
                aliases.insert(pkg.replace('-', "_"), comp.id.clone());
            }
            if let Some(lib) = parsed
                .get("lib")
                .and_then(|lib| lib.get("name"))
                .and_then(|name| name.as_str())
            {
                aliases.insert(lib.to_string(), comp.id.clone());
            }
        }
    }
    aliases
}

fn collect_cargo_manifest_edges(
    repo_root: &Path,
    components: &BTreeMap<String, DiscoveredComponent>,
    aliases: &BTreeMap<String, String>,
    raw_edges: &mut BTreeMap<(String, String), BTreeSet<String>>,
) {
    for comp in components.values() {
        let rel_manifest = format!("{}/Cargo.toml", comp.root_path);
        let Ok(text) = fs::read_to_string(repo_root.join(&rel_manifest)) else {
            continue;
        };
        let Ok(parsed) = parse_toml(&text) else {
            continue;
        };

        let Some(deps) = parsed.get("dependencies").and_then(|d| d.as_object()) else {
            continue;
        };

        for (dep_key, dep_val) in deps.iter() {
            let pkg_name = dep_val
                .get("package")
                .and_then(|pkg| pkg.as_str())
                .unwrap_or(dep_key.as_str());
            let Some(target_id) = aliases.get(pkg_name).or_else(|| aliases.get(dep_key)) else {
                continue;
            };
            if target_id == &comp.id {
                continue;
            }
            raw_edges
                .entry((comp.id.clone(), target_id.clone()))
                .or_default()
                .insert(rel_manifest.clone());
        }
    }
}

fn resolve_component_for_path(
    rel_path: &str,
    existing_spec: Option<&ArchitectureSpec>,
    components: &mut BTreeMap<String, DiscoveredComponent>,
    aliases: &mut BTreeMap<String, String>,
) -> String {
    if let Some(spec) = existing_spec {
        for rule in &spec.components {
            if rule.paths.iter().any(|pattern| path_matches_glob(rel_path, pattern)) {
                return rule.id.clone();
            }
        }
    }
    for comp in components.values() {
        let prefix = format!("{}/", comp.root_path.trim_end_matches('/'));
        if rel_path.starts_with(&prefix) {
            return comp.id.clone();
        }
    }

    let segments: Vec<&str> = rel_path.split('/').collect();
    let (group_name, root_path) =
        if segments.len() >= 4 && segments[0] == "api" && segments[1] == "lib" {
            (
                format!("api-{}", segments[3]),
                format!("api/lib/{}/{}", segments[2], segments[3]),
            )
        } else if segments.len() >= 2 && segments[0] == "src" {
            (segments[1].to_string(), format!("src/{}", segments[1]))
        } else if segments.len() >= 2 {
            (segments[0].to_string(), segments[0].to_string())
        } else {
            ("root".to_string(), ".".to_string())
        };
    let id = format!("component.{}", sanitize_id(&group_name));
    components.entry(id.clone()).or_insert_with(|| {
        aliases.insert(group_name.clone(), id.clone());
        aliases.insert(group_name.replace('-', "_"), id.clone());
        DiscoveredComponent {
            id: id.clone(),
            name: humanize_name(&group_name),
            layer: classify_layer(&group_name, &root_path),
            description: format!("Auto-discovered module group rooted at `{root_path}`."),
            root_path,
            file_paths: Vec::new(),
            symbols: Vec::new(),
            function_edges: Vec::new(),
        }
    });
    id
}

fn resolve_import_target(
    source_comp: &str,
    rel_path: &str,
    module: &str,
    aliases: &BTreeMap<String, String>,
) -> Option<String> {
    if module.starts_with("crate::")
        || module.starts_with("self::")
        || module.starts_with("super::")
    {
        return None;
    }
    let root_ident = module
        .trim_start_matches("@/")
        .trim_start_matches("~/")
        .trim_start_matches('@')
        .split([':', '/'])
        .next()
        .unwrap_or("")
        .trim();
    if let Some(target) = aliases.get(root_ident) {
        return Some(target.clone());
    }
    if module.starts_with('.') {
        let parent = Path::new(rel_path).parent()?;
        let joined = parent.join(module);
        let normalized = joined.to_string_lossy().replace('\\', "/");
        for (alias, comp_id) in aliases {
            if comp_id != source_comp && normalized.contains(&format!("/{alias}/")) {
                return Some(comp_id.clone());
            }
        }
    }
    None
}

fn collect_static_overlays(
    component_id: &str,
    rel_path: &str,
    blob_sha: &str,
    content: &str,
    symbols: &[SymbolEntry],
    overlays: &mut Vec<OverlayEntry>,
) {
    for (idx, line) in content.lines().enumerate() {
        let line_no = (idx as i64) + 1;
        let trimmed = line.trim();

        if let Some(route) = extract_route_literal(trimmed) {
            overlays.push(build_route_overlay(
                component_id,
                rel_path,
                blob_sha,
                line_no,
                route,
                symbols,
            ));
        }

        if trimmed.contains("names: &[") && rel_path.contains("cli") {
            let cmd_name = extract_first_quoted(trimmed).unwrap_or_else(|| "cli".to_string());
            overlays.push(build_cli_overlay(
                component_id,
                rel_path,
                blob_sha,
                line_no,
                &cmd_name,
                symbols,
            ));
        }
    }
}

fn build_route_overlay(
    component_id: &str,
    rel_path: &str,
    blob_sha: &str,
    line_no: i64,
    route: String,
    symbols: &[SymbolEntry],
) -> OverlayEntry {
    let enclosing = enclosing_symbol(symbols, line_no);
    let symbol_id = enclosing.map(|sym| sym.id.clone());
    let handler_label = enclosing.map_or_else(|| "handler".to_string(), |sym| sym.name.clone());

    let route_step = FlowStep {
        kind: "route".to_string(),
        label: route.clone(),
        file: rel_path.to_string(),
        line: line_no,
    };
    let handler_step = FlowStep {
        kind: "handler".to_string(),
        label: handler_label,
        file: rel_path.to_string(),
        line: line_no,
    };

    OverlayEntry {
        id: format!("flow:{rel_path}:{line_no}"),
        component_id: component_id.to_string(),
        symbol_id,
        blob_sha: blob_sha.to_string(),
        kind: OverlayKind::BackendFlow,
        provenance: Provenance::Resolved,
        capture_mode: None,
        stubbed_deps: Vec::new(),
        title: format!("Route {route}"),
        route_or_command: route,
        asset_path: None,
        bboxes: Vec::new(),
        flow_steps: vec![route_step, handler_step],
        cli_flags: Vec::new(),
        stale: false,
    }
}

fn build_cli_overlay(
    component_id: &str,
    rel_path: &str,
    blob_sha: &str,
    line_no: i64,
    cmd_name: &str,
    symbols: &[SymbolEntry],
) -> OverlayEntry {
    OverlayEntry {
        id: format!("cli:{rel_path}:{line_no}"),
        component_id: component_id.to_string(),
        symbol_id: enclosing_symbol(symbols, line_no).map(|sym| sym.id.clone()),
        blob_sha: blob_sha.to_string(),
        kind: OverlayKind::CliSnapshot,
        provenance: Provenance::Resolved,
        capture_mode: None,
        stubbed_deps: Vec::new(),
        title: format!("ultron {cmd_name}"),
        route_or_command: format!("ultron {cmd_name} --help"),
        asset_path: None,
        bboxes: Vec::new(),
        flow_steps: Vec::new(),
        cli_flags: vec!["--help".to_string()],
        stale: false,
    }
}

fn enclosing_symbol(symbols: &[SymbolEntry], line: i64) -> Option<&SymbolEntry> {
    symbols
        .iter()
        .filter(|sym| sym.line <= line && line <= sym.end_line)
        .max_by_key(|sym| sym.line)
}

fn extract_route_literal(trimmed: &str) -> Option<String> {
    let is_route_call = trimmed.contains(".route(")
        || trimmed.contains("app.get(")
        || trimmed.contains("app.post(")
        || trimmed.contains("router.get(")
        || trimmed.contains("router.post(")
        || trimmed.starts_with("@app.get(")
        || trimmed.starts_with("@app.post(");
    if !is_route_call {
        return None;
    }
    let quoted = extract_first_quoted(trimmed)?;
    if quoted.starts_with('/') {
        Some(quoted)
    } else {
        None
    }
}

fn extract_first_quoted(text: &str) -> Option<String> {
    for quote in ['"', '\''] {
        if let Some(start) = text.find(quote) {
            let rest = &text[start + 1..];
            if let Some(end) = rest.find(quote) {
                return Some(rest[..end].to_string());
            }
        }
    }
    None
}

fn read_component_description(dir: &Path) -> Option<String> {
    let cargo = fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let value = parse_toml(&cargo).ok()?;
    value
        .get("package")?
        .get("description")?
        .as_str()
        .map(str::to_string)
}

pub(crate) fn classify_layer(name: &str, root_path: &str) -> ArchLayer {
    let lower = format!("{name} {root_path}").to_ascii_lowercase();
    if lower.contains("ui")
        || lower.contains("web")
        || lower.contains("frontend")
        || lower.contains("tui")
        || lower.contains("interactive")
    {
        ArchLayer::Ui
    } else if lower.contains("cli") || lower.contains("cmd") {
        ArchLayer::Cli
    } else if lower.contains("server")
        || lower.contains("api")
        || lower.contains("http")
        || lower.contains("rpc")
        || lower.contains("websocket")
        || lower.contains("protocol")
        || lower.contains("daemon")
        || lower.contains("mcp")
    {
        ArchLayer::ApiFlow
    } else if lower.contains("store")
        || lower.contains("db")
        || lower.contains("sql")
        || lower.contains("knowledge")
        || lower.contains("session-file")
        || lower.contains("journal")
        || lower.contains("durable")
        || lower.contains("memory")
        || lower.contains("hindsight")
    {
        ArchLayer::StorageInfra
    } else if lower.contains("theme")
        || lower.contains("telemetry")
        || lower.contains("config")
        || lower.contains("jsrt")
        || lower.contains("signals")
        || lower.contains("usage")
        || lower.contains("check")
    {
        ArchLayer::CrossCutting
    } else {
        ArchLayer::DomainFsm
    }
}

pub(crate) fn path_matches_glob(path: &str, pattern: &str) -> bool {
    let mut cleaned = pattern.trim();
    while let Some(rest) = cleaned.strip_prefix("./") {
        cleaned = rest;
    }
    let cleaned = cleaned.trim_start_matches('/').trim_end_matches('/');
    if cleaned.is_empty() || cleaned == "." || cleaned == "**" || cleaned == "*" {
        return !path.contains('/');
    }
    if let Some(prefix) = cleaned.strip_suffix("/**") {
        return path.starts_with(&format!("{prefix}/")) || path == prefix;
    }
    if let Some(prefix) = cleaned.strip_suffix('*') {
        return path.starts_with(prefix);
    }
    path == cleaned
}

fn is_skipped_dir(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | "_build"
            | "deps"
            | ".venv"
            | "__pycache__"
            | ".ruff_cache"
            | "playwright-report"
            | "test-results"
    )
}

fn sanitize_id(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

fn humanize_name(name: &str) -> String {
    name.split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_sha256(bytes: &[u8]) -> String {
    let digest = sha256(bytes);
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn append_file_call_edges(
    rel_path: &str,
    symbols: &[SymbolEntry],
    calls: &[knowledge::extract::Call],
    out: &mut Vec<FunctionEdge>,
) {
    let by_name: BTreeMap<&str, &SymbolEntry> =
        symbols.iter().map(|sym| (sym.name.as_str(), sym)).collect();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for call in calls {
        let Some(caller_name) = call.caller.as_deref() else {
            continue;
        };
        let Some(caller_sym) = by_name.get(caller_name) else {
            continue;
        };
        let Some(callee_sym) = by_name.get(call.callee.as_str()) else {
            continue;
        };
        if caller_sym.id == callee_sym.id {
            continue;
        }
        let key = (caller_sym.id.clone(), callee_sym.id.clone());
        if seen.insert(key) && out.len() < 400 {
            out.push(FunctionEdge {
                id: format!("{}->{}", caller_sym.id, callee_sym.id),
                source: caller_sym.id.clone(),
                target: callee_sym.id.clone(),
                caller_name: caller_sym.name.clone(),
                callee_name: callee_sym.name.clone(),
                file: rel_path.to_string(),
                line: call.line,
            });
        }
    }
}
