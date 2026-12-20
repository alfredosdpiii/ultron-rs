//! GitHub Next Projections engine: deterministic multi-lens extraction, rename-aware diffing, and rule verdicts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonValue, expect_object, impl_json_string_enum,
    impl_json_struct, json_object, require_field,
};

use crate::ael::{AelAuditSummary, is_public_symbol};
use crate::discover::{DiscoveredFile, DiscoveredGraph};
use crate::model::{
    ArchitectureEdge, ComponentNode, EdgeStatus, InvariantItem, RouteAuthBoundary, SideEffect,
    StateMachine, SymbolEntry, WorkbenchSnapshot,
};
use crate::reflexion::ReflexionResult;
use crate::walk::walk_dir;

const PROP_PROTECTED: &str = "protected";
const PROP_TRUE: &str = "true";
const PROP_FALSE: &str = "false";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProjectionKind {
    Architecture,
    PublicApi,
    AelSpec,
    StateAndFlows,
    CiAndVerify,
}

impl_json_string_enum!(ProjectionKind {
    Architecture => "architecture",
    PublicApi => "public_api",
    AelSpec => "ael_spec",
    StateAndFlows => "state_and_flows",
    CiAndVerify => "ci_and_verify",
});

impl ProjectionKind {
    #[must_use]
    pub fn all() -> &'static [Self] {
        &[
            Self::Architecture,
            Self::PublicApi,
            Self::AelSpec,
            Self::StateAndFlows,
            Self::CiAndVerify,
        ]
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Architecture => "architecture",
            Self::PublicApi => "public_api",
            Self::AelSpec => "ael_spec",
            Self::StateAndFlows => "state_and_flows",
            Self::CiAndVerify => "ci_and_verify",
        }
    }

    #[must_use]
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "architecture" | "arch" => Some(Self::Architecture),
            "public_api" | "api" | "public-api" => Some(Self::PublicApi),
            "ael_spec" | "ael" | "ael-spec" => Some(Self::AelSpec),
            "state_and_flows" | "state" | "flows" | "state-and-flows" => Some(Self::StateAndFlows),
            "ci_and_verify" | "ci" | "verify" | "ci-and-verify" => Some(Self::CiAndVerify),
            _ => None,
        }
    }

    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Architecture => "Architecture",
            Self::PublicApi => "Public API",
            Self::AelSpec => "AEL Spec",
            Self::StateAndFlows => "State & Flows",
            Self::CiAndVerify => "CI & Verify",
        }
    }

    #[must_use]
    pub fn description(self) -> &'static str {
        match self {
            Self::Architecture => {
                "Components, architectural layers, and Reflexion dependency boundaries."
            }
            Self::PublicApi => "Exported symbols, HTTP/RPC routes, and handler bindings.",
            Self::AelSpec => {
                "Typed Intent, Architecture, and Reasoning entities plus ownership coverage."
            }
            Self::StateAndFlows => {
                "Finite state machines, auth boundaries, and observed side effects."
            }
            Self::CiAndVerify => {
                "CI workflow jobs, formal models, and automated verification targets."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionEntity {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub group: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub properties: BTreeMap<String, String>,
}

impl_json_struct!(ProjectionEntity {
    required id: "id",
    required kind: "kind",
    required label: "label",
    required group: "group",
    default file: "file" = None,
    default line: "line" = None,
    default properties: "properties" = BTreeMap::new(),
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionRelation {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: String,
    pub label: String,
    pub properties: BTreeMap<String, String>,
}

impl_json_struct!(ProjectionRelation {
    required id: "id",
    required source: "source",
    required target: "target",
    required kind: "kind",
    required label: "label",
    default properties: "properties" = BTreeMap::new(),
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionExtraction {
    pub kind: ProjectionKind,
    pub title: String,
    pub description: String,
    pub revision: String,
    pub entities: Vec<ProjectionEntity>,
    pub relations: Vec<ProjectionRelation>,
}

impl_json_struct!(ProjectionExtraction {
    required kind: "kind",
    required title: "title",
    required description: "description",
    required revision: "revision",
    required entities: "entities",
    required relations: "relations",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeltaStatus {
    Unchanged,
    Added,
    Removed,
    Modified,
    Renamed { previous_id: String },
}

impl JsonEncode for DeltaStatus {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Unchanged => json_object!("type" => "unchanged"),
            Self::Added => json_object!("type" => "added"),
            Self::Removed => json_object!("type" => "removed"),
            Self::Modified => json_object!("type" => "modified"),
            Self::Renamed { previous_id } => json_object!(
                "type" => "renamed",
                "previous_id" => previous_id.as_str(),
            ),
        }
    }
}

impl JsonDecode for DeltaStatus {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        let tag: String = require_field(object, "type")?;
        match tag.as_str() {
            "unchanged" => Ok(Self::Unchanged),
            "added" => Ok(Self::Added),
            "removed" => Ok(Self::Removed),
            "modified" => Ok(Self::Modified),
            "renamed" => Ok(Self::Renamed {
                previous_id: require_field(object, "previous_id")?,
            }),
            other => Err(
                JsonDecodeError::new(format!("unknown DeltaStatus variant '{other}'"))
                    .at_field("type"),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDiff {
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl_json_struct!(FieldDiff {
    required field: "field",
    default before: "before" = None,
    default after: "after" = None,
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionEntityDelta {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub group: String,
    pub status: DeltaStatus,
    pub before: Option<ProjectionEntity>,
    pub after: Option<ProjectionEntity>,
    pub what_changed: Vec<FieldDiff>,
}

impl_json_struct!(ProjectionEntityDelta {
    required id: "id",
    required kind: "kind",
    required label: "label",
    required group: "group",
    required status: "status",
    default before: "before" = None,
    default after: "after" = None,
    required what_changed: "what_changed",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationDeltaStatus {
    Added,
    Removed,
    Unchanged,
}

impl_json_string_enum!(RelationDeltaStatus {
    Added => "added",
    Removed => "removed",
    Unchanged => "unchanged",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionRelationDelta {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: String,
    pub label: String,
    pub status: RelationDeltaStatus,
    pub before: Option<ProjectionRelation>,
    pub after: Option<ProjectionRelation>,
    pub what_changed: Vec<FieldDiff>,
}

impl_json_struct!(ProjectionRelationDelta {
    required id: "id",
    required source: "source",
    required target: "target",
    required kind: "kind",
    required label: "label",
    required status: "status",
    default before: "before" = None,
    default after: "after" = None,
    required what_changed: "what_changed",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionRuleVerdict {
    pub rule_id: String,
    pub title: String,
    pub passed: bool,
    pub severity: String,
    pub message: String,
    pub affected_ids: Vec<String>,
}

impl_json_struct!(ProjectionRuleVerdict {
    required rule_id: "rule_id",
    required title: "title",
    required passed: "passed",
    required severity: "severity",
    required message: "message",
    required affected_ids: "affected_ids",
});

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectionDeltaSummary {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub renamed: usize,
    pub unchanged: usize,
    pub added_relations: usize,
    pub removed_relations: usize,
}

impl_json_struct!(ProjectionDeltaSummary {
    required added: "added",
    required removed: "removed",
    required modified: "modified",
    required renamed: "renamed",
    required unchanged: "unchanged",
    required added_relations: "added_relations",
    required removed_relations: "removed_relations",
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionComparison {
    pub kind: ProjectionKind,
    pub title: String,
    pub description: String,
    pub base_rev: String,
    pub head_rev: String,
    pub entities: Vec<ProjectionEntityDelta>,
    pub relations: Vec<ProjectionRelationDelta>,
    pub rules: Vec<ProjectionRuleVerdict>,
    pub summary: ProjectionDeltaSummary,
}

impl_json_struct!(ProjectionComparison {
    required kind: "kind",
    required title: "title",
    required description: "description",
    required base_rev: "base_rev",
    required head_rev: "head_rev",
    required entities: "entities",
    required relations: "relations",
    required rules: "rules",
    required summary: "summary",
});

/// Inputs for checkout-free multi-lens projection extraction over an in-memory graph revision.
pub struct GraphProjectionInput<'a> {
    pub revision: &'a str,
    pub graph: &'a DiscoveredGraph,
    pub eval: &'a ReflexionResult,
    pub ael: &'a AelAuditSummary,
    pub fsms: &'a [StateMachine],
    pub effects: &'a [SideEffect],
    pub auth: &'a [RouteAuthBoundary],
    pub ci_files: &'a [(String, String)],
}

/// Collects CI workflow and formal verification files from the working tree.
#[must_use]
pub fn collect_ci_files(repo_root: &Path) -> Vec<(String, String)> {
    let entries = walk_dir(repo_root, |path, _is_dir| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        !matches!(
            name,
            ".git" | "target" | "node_modules" | "dist" | "build" | ".venv" | "__pycache__"
        )
    });

    let mut out = Vec::new();
    for entry in entries {
        if !entry.is_file() {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let rel_path = rel.to_string_lossy().replace('\\', "/");
        if is_ci_or_verify_path(&rel_path)
            && let Ok(content) = fs::read_to_string(entry.path())
        {
            out.push((rel_path, content));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[must_use]
pub(crate) fn is_ci_or_verify_path(rel_path: &str) -> bool {
    let is_workflow = rel_path.starts_with(".github/workflows/")
        && (rel_path.ends_with(".yml") || rel_path.ends_with(".yaml"));
    let is_formal = rel_path.ends_with(".tla") || rel_path.ends_with(".qnt");
    let is_tear = rel_path.ends_with(".tear.ts") || rel_path.ends_with(".system.ts");
    is_workflow || is_formal || is_tear
}

/// Extracts all 5 built-in projections from a live [`WorkbenchSnapshot`].
#[must_use]
pub fn extract_all_projections(
    repo_root: &Path,
    snapshot: &WorkbenchSnapshot,
) -> Vec<ProjectionExtraction> {
    let ci_files = collect_ci_files(repo_root);
    let default_ael = AelAuditSummary::default();
    let ael = snapshot.ael.as_ref().unwrap_or(&default_ael);

    vec![
        extract_architecture(&snapshot.revision, &snapshot.components, &snapshot.edges),
        extract_public_api_from_snapshot(repo_root, snapshot),
        extract_ael_spec(&snapshot.revision, ael),
        extract_state_and_flows(
            &snapshot.revision,
            &snapshot.state_machines,
            &snapshot.effects,
            &snapshot.auth_boundaries,
        ),
        extract_ci_and_verify(&snapshot.revision, &ci_files, &snapshot.invariants),
    ]
}

/// Extracts all 5 built-in projections checkout-free from an in-memory [`GraphProjectionInput`].
#[must_use]
pub fn extract_projections_for_graph(
    input: &GraphProjectionInput<'_>,
) -> Vec<ProjectionExtraction> {
    let mut public_api = ProjectionBuilder::new(ProjectionKind::PublicApi, input.revision);
    public_api.append_public_symbols(&input.graph.files);
    public_api.append_routes(input.auth);

    vec![
        extract_architecture(input.revision, &input.eval.components, &input.eval.edges),
        public_api.finish(),
        extract_ael_spec(input.revision, input.ael),
        extract_state_and_flows(input.revision, input.fsms, input.effects, input.auth),
        extract_ci_and_verify(input.revision, input.ci_files, &[]),
    ]
}

struct ProjectionBuilder {
    kind: ProjectionKind,
    revision: String,
    entities: Vec<ProjectionEntity>,
    relations: Vec<ProjectionRelation>,
}

impl ProjectionBuilder {
    fn new(kind: ProjectionKind, revision: &str) -> Self {
        Self {
            kind,
            revision: revision.to_string(),
            entities: Vec::new(),
            relations: Vec::new(),
        }
    }

    fn push_relation(
        &mut self,
        id: String,
        source: String,
        target: String,
        kind: String,
        label: String,
    ) {
        self.relations.push(ProjectionRelation {
            id,
            source,
            target,
            kind,
            label,
            properties: BTreeMap::new(),
        });
    }

    fn append_public_symbols(&mut self, files: &[DiscoveredFile]) {
        for file in files {
            let entities = file
                .symbols
                .iter()
                .filter(|sym| is_public_symbol(file, sym))
                .map(|sym| symbol_entity(&file.component_id, sym, &file.content));
            self.entities.extend(entities);
        }
    }

    fn append_routes(&mut self, auth: &[RouteAuthBoundary]) {
        let sym_ids: BTreeMap<String, String> = self
            .entities
            .iter()
            .map(|e| (e.label.clone(), e.id.clone()))
            .collect();

        for route in auth {
            self.push_route(route, &sym_ids);
        }
    }

    fn push_route(&mut self, route: &RouteAuthBoundary, sym_ids: &BTreeMap<String, String>) {
        let route_id = format!("route:{}:{}", route.method, route.route);
        let properties = prop_map(&[
            ("handler", route.handler.clone()),
            (PROP_PROTECTED, route.protected.to_string()),
            ("guards", route.guards.join(", ")),
        ]);

        self.entities.push(ProjectionEntity {
            id: route_id.clone(),
            kind: "route".to_string(),
            label: format!("{} {}", route.method, route.route),
            group: route.component_id.clone(),
            file: Some(route.file.clone()),
            line: Some(route.line),
            properties,
        });

        let Some(target_sym) = sym_ids.get(&route.handler) else {
            return;
        };
        self.push_relation(
            format!("{route_id}->{target_sym}"),
            route_id,
            target_sym.clone(),
            "handles".to_string(),
            "handles".to_string(),
        );
    }

    fn push_ael_entity(&mut self, spec_path: &str, ent: &crate::ael::AelEntity) {
        let src_id = format!("{}:{}", ent.kind.ref_kind(), ent.id);
        let properties = prop_map(&[
            ("pillar", ent.pillar.as_str().to_string()),
            ("statement", ent.statement.clone()),
            ("category", ent.category.clone().unwrap_or_default()),
            ("rationale", ent.rationale.clone()),
        ]);
        self.entities.push(ProjectionEntity {
            id: src_id.clone(),
            kind: ent.kind.ref_kind().to_string(),
            label: if ent.title.is_empty() {
                ent.id.clone()
            } else {
                ent.title.clone()
            },
            group: ent.pillar.as_str().to_string(),
            file: Some(spec_path.to_string()),
            line: None,
            properties,
        });
        for u in &ent.uses {
            let dst = format!("{}:{}", u.target.kind, u.target.id);
            let label = if u.purpose.is_empty() {
                "uses"
            } else {
                u.purpose.as_str()
            };
            self.push_relation(
                format!("{src_id}-uses->{dst}"),
                src_id.clone(),
                dst,
                "uses".to_string(),
                label.to_string(),
            );
        }
        for f in &ent.forbids {
            let dst = format!("{}:{}", f.target.kind, f.target.id);
            let label = if f.reason.is_empty() {
                "forbids"
            } else {
                f.reason.as_str()
            };
            self.push_relation(
                format!("{src_id}-forbids->{dst}"),
                src_id.clone(),
                dst,
                "forbids".to_string(),
                label.to_string(),
            );
        }
        for (rel_kind, refs) in [
            ("scope", &ent.scope),
            ("governs", &ent.governs),
            ("assumes", &ent.assumes),
            ("implements", &ent.implements),
        ] {
            self.push_ael_refs(&src_id, rel_kind, refs);
        }
    }

    fn push_ael_refs(&mut self, src_id: &str, rel_kind: &str, refs: &[crate::ael::AelRef]) {
        for r in refs {
            let dst = format!("{}:{}", r.kind, r.id);
            self.push_relation(
                format!("{src_id}-{rel_kind}->{dst}"),
                src_id.to_string(),
                dst,
                rel_kind.to_string(),
                rel_kind.to_string(),
            );
        }
    }

    fn finish(self) -> ProjectionExtraction {
        ProjectionExtraction {
            kind: self.kind,
            title: self.kind.title().to_string(),
            description: self.kind.description().to_string(),
            revision: self.revision,
            entities: self.entities,
            relations: self.relations,
        }
    }
}

fn prop_map(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

fn extract_architecture(
    revision: &str,
    components: &[ComponentNode],
    edges: &[ArchitectureEdge],
) -> ProjectionExtraction {
    let mut b = ProjectionBuilder::new(ProjectionKind::Architecture, revision);
    for comp in components {
        let properties = prop_map(&[
            ("layer", comp.layer.label().to_string()),
            ("file_count", comp.file_paths.len().to_string()),
            ("symbol_count", comp.symbols.len().to_string()),
            ("violation_count", comp.violation_count.to_string()),
            ("uses", comp.uses.join(", ")),
            ("forbids", comp.forbids.join(", ")),
        ]);
        b.entities.push(ProjectionEntity {
            id: comp.id.clone(),
            kind: "component".to_string(),
            label: comp.name.clone(),
            group: comp.layer.label().to_string(),
            file: Some(comp.root_path.clone()),
            line: None,
            properties,
        });
    }
    for edge in edges {
        let status_str = edge_status_str(edge.status).to_string();
        let properties = prop_map(&[
            ("status", status_str.clone()),
            (
                "provenance",
                format!("{:?}", edge.provenance).to_ascii_lowercase(),
            ),
            ("evidence_count", edge.evidence_files.len().to_string()),
        ]);
        b.relations.push(ProjectionRelation {
            id: format!("{}->{}", edge.source, edge.target),
            source: edge.source.clone(),
            target: edge.target.clone(),
            kind: status_str,
            label: edge.label.clone(),
            properties,
        });
    }
    b.finish()
}

fn extract_public_api_from_snapshot(
    repo_root: &Path,
    snapshot: &WorkbenchSnapshot,
) -> ProjectionExtraction {
    let mut b = ProjectionBuilder::new(ProjectionKind::PublicApi, &snapshot.revision);
    let mut file_cache: BTreeMap<String, String> = BTreeMap::new();
    for comp in &snapshot.components {
        for sym in &comp.symbols {
            let content = file_cache.entry(sym.file.clone()).or_insert_with(|| {
                fs::read_to_string(repo_root.join(&sym.file)).unwrap_or_default()
            });
            let probe = DiscoveredFile {
                rel_path: sym.file.clone(),
                component_id: comp.id.clone(),
                blob_sha: sym.blob_sha.clone(),
                content: content.clone(),
                symbols: Vec::new(),
                imports: Vec::new(),
                constructs: Vec::new(),
            };
            if is_public_symbol(&probe, sym) {
                b.entities.push(symbol_entity(&comp.id, sym, content));
            }
        }
    }
    b.append_routes(&snapshot.auth_boundaries);
    b.finish()
}

fn symbol_entity(comp_id: &str, sym: &SymbolEntry, file_content: &str) -> ProjectionEntity {
    let mut properties = prop_map(&[
        ("component", comp_id.to_string()),
        ("signature_kind", sym.kind.clone()),
        ("visibility", "public".to_string()),
        ("parent", sym.parent.clone().unwrap_or_default()),
    ]);
    if let Some(sig) = extract_symbol_signature(file_content, sym.line) {
        properties.insert("signature".to_string(), sig);
    }
    ProjectionEntity {
        id: sym.id.clone(),
        kind: sym.kind.clone(),
        label: sym.name.clone(),
        group: comp_id.to_string(),
        file: Some(sym.file.clone()),
        line: Some(sym.line),
        properties,
    }
}

fn extract_symbol_signature(file_content: &str, line: i64) -> Option<String> {
    let idx = usize::try_from(line.checked_sub(1)?).ok()?;
    let raw = file_content.lines().nth(idx)?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed
        .strip_suffix("{}")
        .or_else(|| collapsed.strip_suffix("{ }"))
        .or_else(|| collapsed.strip_suffix('{'))
        .unwrap_or(&collapsed)
        .trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn extract_ael_spec(revision: &str, ael: &AelAuditSummary) -> ProjectionExtraction {
    let mut b = ProjectionBuilder::new(ProjectionKind::AelSpec, revision);
    for ent in &ael.entities {
        b.push_ael_entity(&ael.spec_path, ent);
    }
    for path in &ael.unowned_files {
        b.entities.push(ProjectionEntity {
            id: format!("unowned:{path}"),
            kind: "unowned_file".to_string(),
            label: path.clone(),
            group: "diagnostics".to_string(),
            file: Some(path.clone()),
            line: None,
            properties: prop_map(&[("status", "unowned".to_string())]),
        });
    }
    b.finish()
}

fn extract_state_and_flows(
    revision: &str,
    fsms: &[StateMachine],
    effects: &[SideEffect],
    auth: &[RouteAuthBoundary],
) -> ProjectionExtraction {
    let mut b = ProjectionBuilder::new(ProjectionKind::StateAndFlows, revision);
    for fsm in fsms {
        let properties = prop_map(&[
            ("states", fsm.states.join(", ")),
            ("transition_count", fsm.transitions.len().to_string()),
            ("tier", format!("{:?}", fsm.tier).to_ascii_lowercase()),
        ]);
        b.entities.push(ProjectionEntity {
            id: fsm.id.clone(),
            kind: "state_machine".to_string(),
            label: fsm.name.clone(),
            group: fsm.component_id.clone(),
            file: Some(fsm.anchor_file.clone()),
            line: Some(fsm.anchor_line),
            properties,
        });
        for tr in &fsm.transitions {
            b.push_relation(
                format!("{}:{}->{}", fsm.id, tr.from, tr.to),
                fsm.id.clone(),
                format!("{}:{}", fsm.id, tr.to),
                "transition".to_string(),
                format!("{} -> {} ({})", tr.from, tr.to, tr.event),
            );
        }
    }
    for route in auth {
        let properties = prop_map(&[
            ("method", route.method.clone()),
            ("route", route.route.clone()),
            ("handler", route.handler.clone()),
            (PROP_PROTECTED, route.protected.to_string()),
            ("guards", route.guards.join(", ")),
        ]);
        b.entities.push(ProjectionEntity {
            id: format!("auth:{}:{}", route.method, route.route),
            kind: "auth_boundary".to_string(),
            label: format!("{} {}", route.method, route.route),
            group: route.component_id.clone(),
            file: Some(route.file.clone()),
            line: Some(route.line),
            properties,
        });
    }
    let mut seen_effects = BTreeSet::new();
    for eff in effects {
        let eff_id = format!("effect:{}:{}:{}", eff.component_id, eff.kind, eff.target);
        if !seen_effects.insert(eff_id.clone()) {
            continue;
        }
        let properties = prop_map(&[
            ("effect_kind", eff.kind.clone()),
            ("target", eff.target.clone()),
            (
                "provenance",
                format!("{:?}", eff.provenance).to_ascii_lowercase(),
            ),
        ]);
        b.entities.push(ProjectionEntity {
            id: eff_id,
            kind: "side_effect".to_string(),
            label: format!("{}: {}", eff.kind, eff.target),
            group: eff.component_id.clone(),
            file: Some(eff.file.clone()),
            line: Some(eff.line),
            properties,
        });
    }
    b.finish()
}

fn extract_ci_and_verify(
    revision: &str,
    ci_files: &[(String, String)],
    invariants: &[InvariantItem],
) -> ProjectionExtraction {
    let mut b = ProjectionBuilder::new(ProjectionKind::CiAndVerify, revision);
    for (path, content) in ci_files {
        if path.starts_with(".github/workflows/") {
            parse_workflow_jobs(path, content, &mut b);
        } else {
            let kind = if path.ends_with(".tla") || path.ends_with(".qnt") {
                "formal_spec"
            } else {
                "tear_suite"
            };
            b.entities.push(ProjectionEntity {
                id: format!("{kind}:{path}"),
                kind: kind.to_string(),
                label: path.rsplit('/').next().unwrap_or(path).to_string(),
                group: kind.to_string(),
                file: Some(path.clone()),
                line: Some(1),
                properties: prop_map(&[("lines", content.lines().count().to_string())]),
            });
        }
    }
    for inv in invariants {
        let properties = prop_map(&[
            ("tier", format!("{:?}", inv.tier).to_ascii_lowercase()),
            (
                "check_command",
                inv.check_command.clone().unwrap_or_default(),
            ),
        ]);
        b.entities.push(ProjectionEntity {
            id: inv.id.clone(),
            kind: "invariant".to_string(),
            label: inv.title.clone(),
            group: "invariants".to_string(),
            file: Some(inv.anchor_file.clone()),
            line: Some(inv.anchor_line),
            properties,
        });
    }
    b.finish()
}

struct WorkflowJobSpec {
    line: usize,
    needs: Vec<String>,
    runs_on: Option<String>,
}

fn scan_workflow_jobs(content: &str) -> BTreeMap<String, WorkflowJobSpec> {
    let mut in_jobs = false;
    let mut current_job: Option<String> = None;
    let mut jobs: BTreeMap<String, WorkflowJobSpec> = BTreeMap::new();

    for (idx, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            in_jobs = trimmed == "jobs:";
            current_job = None;
            continue;
        }
        if !in_jobs {
            continue;
        }
        if indent == 2 && trimmed.ends_with(':') {
            let job_name = trimmed.trim_end_matches(':').trim().to_string();
            jobs.entry(job_name.clone()).or_insert(WorkflowJobSpec {
                line: idx + 1,
                needs: Vec::new(),
                runs_on: None,
            });
            current_job = Some(job_name);
        } else if let Some(job) = current_job.as_deref().and_then(|k| jobs.get_mut(k)) {
            update_job_metadata(trimmed, job);
        }
    }
    jobs
}

fn update_job_metadata(trimmed: &str, job: &mut WorkflowJobSpec) {
    if let Some(runs_on) = trimmed.strip_prefix("runs-on:") {
        job.runs_on = Some(runs_on.trim().to_string());
    } else if let Some(needs) = trimmed.strip_prefix("needs:") {
        let cleaned = needs.trim().trim_matches(['[', ']']);
        job.needs.extend(
            cleaned
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        );
    }
}

fn parse_workflow_jobs(path: &str, content: &str, b: &mut ProjectionBuilder) {
    let workflow_name = content
        .lines()
        .find_map(|l| {
            l.strip_prefix("name:")
                .map(|s| s.trim().trim_matches(['"', '\'']).to_string())
        })
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path).to_string());

    for (job, spec) in scan_workflow_jobs(content) {
        let job_id = format!("ci:{path}:{job}");
        let properties = prop_map(&[
            ("workflow", workflow_name.clone()),
            ("runs_on", spec.runs_on.unwrap_or_default()),
            ("needs", spec.needs.join(", ")),
        ]);
        b.entities.push(ProjectionEntity {
            id: job_id.clone(),
            kind: "ci_job".to_string(),
            label: format!("{workflow_name} / {job}"),
            group: workflow_name.clone(),
            file: Some(path.to_string()),
            line: Some(spec.line as i64),
            properties,
        });
        for dep in spec.needs {
            let dep_id = format!("ci:{path}:{dep}");
            b.push_relation(
                format!("{dep_id}->{job_id}"),
                dep_id,
                job_id.clone(),
                "needs".to_string(),
                "needs".to_string(),
            );
        }
    }
}

mod compare;
pub use compare::compare_extractions;
use compare::edge_status_str;
