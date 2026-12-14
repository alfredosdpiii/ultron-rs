//! Effects, auth boundary chains, and end-to-end entity flow extraction.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

use crate::discover::DiscoveredFile;
use crate::model::{EntityFlow, OverlayEntry, Provenance, RouteAuthBoundary, SideEffect};

static EX_ROUTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*(get|post|put|patch|delete)\s+"([^"]+)"\s*,\s*([A-Za-z0-9_.]+)\s*,\s*:([a-zA-Z0-9_]+)"#)
        .expect("valid ex route regex")
});
static PIPE_THROUGH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"pipe_through\s*\[([^\]]+)\]").expect("valid pipe_through regex"));
static SCHEMA_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"schema\s+"([a-zA-Z0-9_]+)""#).expect("valid schema regex"));
static SQL_TABLE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:INSERT\s+INTO|UPDATE|DELETE\s+FROM|CREATE\s+TABLE(?:\s+IF\s+NOT\s+EXISTS)?)\s+([a-zA-Z0-9_]+)")
        .expect("valid sql table regex")
});

/// Extracted effects, auth guard chains, and domain entity flows across the repository.
pub struct EffectsIndex {
    pub effects: Vec<SideEffect>,
    pub auth_boundaries: Vec<RouteAuthBoundary>,
    pub entity_flows: Vec<EntityFlow>,
}

/// Scans all discovered files for side effects, route auth chains, and end-to-end entity flows.
#[must_use]
pub fn extract_effects_and_flows(files: &[DiscoveredFile], overlays: &[OverlayEntry]) -> EffectsIndex {
    let mut effects = Vec::new();
    let mut auth_boundaries = Vec::new();
    let mut entities: BTreeMap<String, EntityAcc> = BTreeMap::new();

    for file in files {
        scan_file_effects(file, &mut effects);
        scan_route_auth_boundaries(file, &mut auth_boundaries);
        scan_entity_references(file, &mut entities);
    }

    for (entity_name, acc) in &mut entities {
        for ov in overlays {
            if ov.title.to_ascii_lowercase().contains(entity_name) && !acc.screens.contains(&ov.title) {
                acc.screens.push(ov.title.clone());
            }
        }
    }

    let entity_flows = entities
        .into_iter()
        .filter(|(_, acc)| {
            !acc.schema_files.is_empty() && (!acc.backend_files.is_empty() || !acc.frontend_files.is_empty())
        })
        .map(|(name, acc)| EntityFlow {
            name: capitalize(&name),
            schema_files: acc.schema_files.into_iter().collect(),
            backend_files: acc.backend_files.into_iter().collect(),
            frontend_files: acc.frontend_files.into_iter().collect(),
            screens: acc.screens,
        })
        .take(24)
        .collect();

    effects.truncate(200);
    auth_boundaries.truncate(120);

    EffectsIndex {
        effects,
        auth_boundaries,
        entity_flows,
    }
}

#[derive(Default)]
struct EntityAcc {
    schema_files: BTreeSet<String>,
    backend_files: BTreeSet<String>,
    frontend_files: BTreeSet<String>,
    screens: Vec<String>,
}

fn scan_file_effects(file: &DiscoveredFile, out: &mut Vec<SideEffect>) {
    for (idx, line) in file.content.lines().enumerate() {
        let line_no = (idx as i64) + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.contains("Repo.insert") || trimmed.contains("Repo.update") || trimmed.contains("Repo.delete") {
            out.push(SideEffect {
                kind: "db_write".to_string(),
                target: extract_repo_target(trimmed),
                component_id: file.component_id.clone(),
                file: file.rel_path.clone(),
                line: line_no,
                provenance: Provenance::Resolved,
            });
        } else if let Some(caps) = SQL_TABLE_RE.captures(trimmed)
            && let Some(table) = caps.get(1)
        {
            out.push(SideEffect {
                kind: "db_write".to_string(),
                target: table.as_str().to_string(),
                component_id: file.component_id.clone(),
                file: file.rel_path.clone(),
                line: line_no,
                provenance: Provenance::Resolved,
            });
        } else if trimmed.contains("Req.post")
            || trimmed.contains("Req.get")
            || trimmed.contains("reqwest::")
            || trimmed.contains("fetch(")
        {
            out.push(SideEffect {
                kind: "http_out".to_string(),
                target: basename(&file.rel_path).to_string(),
                component_id: file.component_id.clone(),
                file: file.rel_path.clone(),
                line: line_no,
                provenance: Provenance::Resolved,
            });
        } else if trimmed.contains("Oban.insert") || trimmed.contains("Mailer.deliver") {
            let kind = if trimmed.contains("Mailer") {
                "email_send"
            } else {
                "queue_publish"
            };
            out.push(SideEffect {
                kind: kind.to_string(),
                target: basename(&file.rel_path).to_string(),
                component_id: file.component_id.clone(),
                file: file.rel_path.clone(),
                line: line_no,
                provenance: Provenance::Resolved,
            });
        }
    }
}

fn scan_route_auth_boundaries(file: &DiscoveredFile, out: &mut Vec<RouteAuthBoundary>) {
    if !file.rel_path.contains("router") && !file.rel_path.contains("routes") {
        return;
    }
    let mut current_guards: Vec<String> = Vec::new();
    for (idx, line) in file.content.lines().enumerate() {
        let line_no = (idx as i64) + 1;
        let trimmed = line.trim();
        if let Some(caps) = PIPE_THROUGH_RE.captures(trimmed)
            && let Some(list) = caps.get(1)
        {
            current_guards = list
                .as_str()
                .split(',')
                .map(|item| item.trim().trim_start_matches(':').to_string())
                .filter(|item| !item.is_empty())
                .collect();
            continue;
        }
        if trimmed == "end" && !current_guards.is_empty() {
            current_guards.clear();
            continue;
        }
        if let Some(caps) = EX_ROUTE_RE.captures(trimmed)
            && let (Some(method), Some(route), Some(controller), Some(action)) =
                (caps.get(1), caps.get(2), caps.get(3), caps.get(4))
        {
            let protected = current_guards.iter().any(|guard| {
                let lower = guard.to_ascii_lowercase();
                lower.contains("auth") || lower.contains("admin") || lower.contains("tenant") || lower.contains("csrf")
            });
            out.push(RouteAuthBoundary {
                route: route.as_str().to_string(),
                method: method.as_str().to_ascii_uppercase(),
                handler: format!("{}::{}", controller.as_str(), action.as_str()),
                component_id: file.component_id.clone(),
                guards: current_guards.clone(),
                protected,
                file: file.rel_path.clone(),
                line: line_no,
            });
        }
    }
}

fn scan_entity_references(file: &DiscoveredFile, entities: &mut BTreeMap<String, EntityAcc>) {
    for line in file.content.lines() {
        if let Some(caps) = SCHEMA_RE.captures(line)
            && let Some(table) = caps.get(1)
        {
            let key = singularize(table.as_str());
            entities
                .entry(key)
                .or_default()
                .schema_files
                .insert(file.rel_path.clone());
        }
    }

    let lower_path = file.rel_path.to_ascii_lowercase();
    let is_frontend = lower_path.ends_with(".tsx") || lower_path.ends_with(".ts");
    let is_backend = lower_path.ends_with(".ex") || lower_path.ends_with(".rs") || lower_path.ends_with(".py");
    for stem_token in lower_path.split(|c: char| !c.is_ascii_alphanumeric()) {
        if stem_token.len() < 4 {
            continue;
        }
        let key = singularize(stem_token);
        if matches!(
            key.as_str(),
            "patient"
                | "appointment"
                | "user"
                | "visit"
                | "treatment"
                | "payment"
                | "service"
                | "inventory"
                | "task"
                | "organization"
        ) {
            let acc = entities.entry(key).or_default();
            if is_frontend {
                acc.frontend_files.insert(file.rel_path.clone());
            } else if is_backend {
                acc.backend_files.insert(file.rel_path.clone());
            }
        }
    }
}

fn extract_repo_target(trimmed: &str) -> String {
    if let Some(pos) = trimmed.find("Repo.") {
        let rest = &trimmed[pos..];
        return rest.chars().take(40).collect();
    }
    "Repo".to_string()
}

fn singularize(word: &str) -> String {
    if let Some(base) = word.strip_suffix("ies") {
        format!("{base}y")
    } else if let Some(base) = word.strip_suffix('s')
        && !word.ends_with("ss")
    {
        base.to_string()
    } else {
        word.to_string()
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => String::new(),
    }
}
