//! Serializable domain models for the Ultron Architecture Workbench.

use std::fmt;

use ultron_json::{JsonDecodeError, JsonError, JsonParseError, impl_json_string_enum, impl_json_struct};

/// Discrete architectural stratum used for both 2D grouping and 2.5D stacked planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArchLayer {
    Ui,
    Cli,
    ApiFlow,
    DomainFsm,
    StorageInfra,
    CrossCutting,
}

impl_json_string_enum!(ArchLayer {
    Ui => "ui",
    Cli => "cli",
    ApiFlow => "api_flow",
    DomainFsm => "domain_fsm",
    StorageInfra => "storage_infra",
    CrossCutting => "cross_cutting",
});

impl ArchLayer {
    /// Human-readable display label for UI chrome and 2.5D plane headers.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            ArchLayer::Ui => "UI",
            ArchLayer::Cli => "CLI",
            ArchLayer::ApiFlow => "API & Flows",
            ArchLayer::DomainFsm => "Domain & State",
            ArchLayer::StorageInfra => "Storage & Infra",
            ArchLayer::CrossCutting => "Cross-cutting",
        }
    }

    /// Vertical stack index for 2.5D tilted planes (0 = bottom, 5 = top).
    #[must_use]
    pub fn altitude(self) -> u8 {
        match self {
            ArchLayer::StorageInfra => 0,
            ArchLayer::CrossCutting => 1,
            ArchLayer::DomainFsm => 2,
            ArchLayer::ApiFlow => 3,
            ArchLayer::Cli => 4,
            ArchLayer::Ui => 5,
        }
    }
}

/// Reflexion verdict for an architectural edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeStatus {
    /// Declared `uses` edge verified in real code.
    Convergent,
    /// Actual code dependency violating `forbids` or strict boundaries.
    Divergent,
    /// Declared `uses` edge not found in code (stale architecture spec).
    Absent,
    /// Discovered in code without an explicit rule yet.
    Discovered,
}

impl_json_string_enum!(EdgeStatus {
    Convergent => "convergent",
    Divergent => "divergent",
    Absent => "absent",
    Discovered => "discovered",
});

/// Honest evidence basis for any edge, overlay, or behavioral claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Provenance {
    /// Directly observed in a live traced execution or replay.
    Observed,
    /// Deterministically resolved from compiler/LSP/manifest/AST structure.
    Resolved,
    /// Explicitly declared in `.ultron/architecture.toml` or formal spec.
    Declared,
    /// Inferred by filename/token similarity or regex heuristic.
    Heuristic,
}

impl_json_string_enum!(Provenance {
    Observed => "observed",
    Resolved => "resolved",
    Declared => "declared",
    Heuristic => "heuristic",
});

/// Code-to-reality overlay category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverlayKind {
    UiScreenshot,
    BlueprintSvg,
    BackendFlow,
    CliSnapshot,
}

impl_json_string_enum!(OverlayKind {
    UiScreenshot => "ui_screenshot",
    BlueprintSvg => "blueprint_svg",
    BackendFlow => "backend_flow",
    CliSnapshot => "cli_snapshot",
});

/// Explicit capture mode separating stubbed UI previews from truthful backend replays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureMode {
    UiPreview,
    BehaviorReplay,
}

impl_json_string_enum!(CaptureMode {
    UiPreview => "ui_preview",
    BehaviorReplay => "behavior_replay",
});

/// Side effect performed by a function or module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SideEffect {
    pub kind: String,
    pub target: String,
    pub component_id: String,
    pub file: String,
    pub line: i64,
    pub provenance: Provenance,
}

impl_json_struct!(SideEffect {
    required kind: "kind",
    required target: "target",
    required component_id: "component_id",
    required file: "file",
    required line: "line",
    required provenance: "provenance",
});

/// Auth/middleware guard chain on an HTTP or RPC entry point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteAuthBoundary {
    pub route: String,
    pub method: String,
    pub handler: String,
    pub component_id: String,
    pub guards: Vec<String>,
    pub protected: bool,
    pub file: String,
    pub line: i64,
}

impl_json_struct!(RouteAuthBoundary {
    required route: "route",
    required method: "method",
    required handler: "handler",
    required component_id: "component_id",
    required guards: "guards",
    required protected: "protected",
    required file: "file",
    required line: "line",
});

/// End-to-end domain entity tracked from schema/table through backend and frontend UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntityFlow {
    pub name: String,
    pub schema_files: Vec<String>,
    pub backend_files: Vec<String>,
    pub frontend_files: Vec<String>,
    pub screens: Vec<String>,
}

impl_json_struct!(EntityFlow {
    required name: "name",
    required schema_files: "schema_files",
    required backend_files: "backend_files",
    required frontend_files: "frontend_files",
    required screens: "screens",
});

/// Trust/verification tier for an architectural invariant or state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VerificationTier {
    Proven,
    Tested,
    CodeEnforced,
    Inferred,
}

impl_json_string_enum!(VerificationTier {
    Proven => "proven",
    Tested => "tested",
    CodeEnforced => "code_enforced",
    Inferred => "inferred",
});

/// Current pass/stale/violation status of an invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvariantStatus {
    Passing,
    Impacted,
    Violated,
    Unverified,
}

impl_json_string_enum!(InvariantStatus {
    Passing => "passing",
    Impacted => "impacted",
    Violated => "violated",
    Unverified => "unverified",
});

/// A code symbol indexed inside a component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolEntry {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file: String,
    pub line: i64,
    pub end_line: i64,
    pub parent: Option<String>,
    pub blob_sha: String,
}

impl_json_struct!(SymbolEntry {
    required id: "id",
    required name: "name",
    required kind: "kind",
    required file: "file",
    required line: "line",
    required end_line: "end_line",
    default parent: "parent" = None,
    required blob_sha: "blob_sha",
});

/// A function-to-function call edge inside a component (powers the "Inside Module" function graph).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub caller_name: String,
    pub callee_name: String,
    pub file: String,
    pub line: i64,
}

impl_json_struct!(FunctionEdge {
    required id: "id",
    required source: "source",
    required target: "target",
    required caller_name: "caller_name",
    required callee_name: "callee_name",
    required file: "file",
    required line: "line",
});

/// A high-level architectural component (crate, package, or module group).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentNode {
    pub id: String,
    pub name: String,
    pub layer: ArchLayer,
    pub description: String,
    pub root_path: String,
    pub file_paths: Vec<String>,
    pub symbols: Vec<SymbolEntry>,
    pub function_edges: Vec<FunctionEdge>,
    pub uses: Vec<String>,
    pub forbids: Vec<String>,
    pub used_by: Vec<String>,
    pub violation_count: usize,
    pub overlay_kinds: Vec<OverlayKind>,
}

impl_json_struct!(ComponentNode {
    required id: "id",
    required name: "name",
    required layer: "layer",
    required description: "description",
    required root_path: "root_path",
    required file_paths: "file_paths",
    required symbols: "symbols",
    required function_edges: "function_edges",
    required uses: "uses",
    required forbids: "forbids",
    required used_by: "used_by",
    required violation_count: "violation_count",
    required overlay_kinds: "overlay_kinds",
});

/// A directed dependency or forbidden boundary between two components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchitectureEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub status: EdgeStatus,
    pub provenance: Provenance,
    pub label: String,
    pub evidence_files: Vec<String>,
}

impl_json_struct!(ArchitectureEdge {
    required id: "id",
    required source: "source",
    required target: "target",
    required status: "status",
    required provenance: "provenance",
    required label: "label",
    required evidence_files: "evidence_files",
});

/// One transition edge inside an extracted state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub event: String,
    pub guard: Option<String>,
    pub file: String,
    pub line: i64,
}

impl_json_struct!(StateTransition {
    required from: "from",
    required to: "to",
    required event: "event",
    default guard: "guard" = None,
    required file: "file",
    required line: "line",
});

/// An extracted or anchored state machine tied to a component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateMachine {
    pub id: String,
    pub component_id: String,
    pub name: String,
    pub tier: VerificationTier,
    pub states: Vec<String>,
    pub transitions: Vec<StateTransition>,
    pub anchor_file: String,
    pub anchor_line: i64,
}

impl_json_struct!(StateMachine {
    required id: "id",
    required component_id: "component_id",
    required name: "name",
    required tier: "tier",
    required states: "states",
    required transitions: "transitions",
    required anchor_file: "anchor_file",
    required anchor_line: "anchor_line",
});

/// An architectural or behavioral invariant tied to one or more components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvariantItem {
    pub id: String,
    pub component_ids: Vec<String>,
    pub title: String,
    pub description: String,
    pub tier: VerificationTier,
    pub status: InvariantStatus,
    pub anchor_file: String,
    pub anchor_line: i64,
    pub check_command: Option<String>,
}

impl_json_struct!(InvariantItem {
    required id: "id",
    required component_ids: "component_ids",
    required title: "title",
    required description: "description",
    required tier: "tier",
    required status: "status",
    required anchor_file: "anchor_file",
    required anchor_line: "anchor_line",
    default check_command: "check_command" = None,
});

/// Bounding box for a highlighted UI element inside a captured screenshot.
#[derive(Clone, Debug, PartialEq)]
pub struct UiBoundingBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub relation: String,
    pub selector: Option<String>,
}

impl_json_struct!(UiBoundingBox {
    required x: "x",
    required y: "y",
    required width: "width",
    required height: "height",
    required relation: "relation",
    default selector: "selector" = None,
});

/// Step in a backend request flow overlay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowStep {
    pub kind: String,
    pub label: String,
    pub file: String,
    pub line: i64,
}

impl_json_struct!(FlowStep {
    required kind: "kind",
    required label: "label",
    required file: "file",
    required line: "line",
});

/// A code-to-reality overlay artifact mapped to a symbol or component.
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayEntry {
    pub id: String,
    pub component_id: String,
    pub symbol_id: Option<String>,
    pub blob_sha: String,
    pub kind: OverlayKind,
    pub provenance: Provenance,
    pub capture_mode: Option<CaptureMode>,
    pub stubbed_deps: Vec<String>,
    pub title: String,
    pub route_or_command: String,
    pub asset_path: Option<String>,
    pub bboxes: Vec<UiBoundingBox>,
    pub flow_steps: Vec<FlowStep>,
    pub cli_flags: Vec<String>,
    pub stale: bool,
}

impl_json_struct!(OverlayEntry {
    required id: "id",
    required component_id: "component_id",
    default symbol_id: "symbol_id" = None,
    required blob_sha: "blob_sha",
    required kind: "kind",
    required provenance: "provenance",
    default capture_mode: "capture_mode" = None,
    required stubbed_deps: "stubbed_deps",
    required title: "title",
    required route_or_command: "route_or_command",
    default asset_path: "asset_path" = None,
    required bboxes: "bboxes",
    required flow_steps: "flow_steps",
    required cli_flags: "cli_flags",
    required stale: "stale",
});

/// Top-bar health check summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HealthSummary {
    pub all_checks_pass: bool,
    pub component_count: usize,
    pub edge_count: usize,
    pub violation_count: usize,
    pub cycle_count: usize,
    pub invariant_count: usize,
    pub state_machine_count: usize,
    pub overlay_count: usize,
    pub cycles: Vec<Vec<String>>,
}

impl_json_struct!(HealthSummary {
    required all_checks_pass: "all_checks_pass",
    required component_count: "component_count",
    required edge_count: "edge_count",
    required violation_count: "violation_count",
    required cycle_count: "cycle_count",
    required invariant_count: "invariant_count",
    required state_machine_count: "state_machine_count",
    required overlay_count: "overlay_count",
    required cycles: "cycles",
});

/// A direct cross-container wire from a specific function box in one module to a function box in another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrossFunctionEdge {
    pub id: String,
    pub source_component: String,
    pub source_symbol_id: String,
    pub target_component: String,
    pub target_symbol_id: String,
    pub provenance: Provenance,
    pub label: String,
    pub kind: String,
}

impl_json_struct!(CrossFunctionEdge {
    required id: "id",
    required source_component: "source_component",
    required source_symbol_id: "source_symbol_id",
    required target_component: "target_component",
    required target_symbol_id: "target_symbol_id",
    required provenance: "provenance",
    required label: "label",
    required kind: "kind",
});

/// Complete workbench snapshot served to the Tauri UI and CLI JSON output.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkbenchSnapshot {
    pub repo_name: String,
    pub repo_root: String,
    pub branch: String,
    pub revision: String,
    pub is_dirty: bool,
    pub components: Vec<ComponentNode>,
    pub edges: Vec<ArchitectureEdge>,
    pub cross_function_edges: Vec<CrossFunctionEdge>,
    pub effects: Vec<SideEffect>,
    pub auth_boundaries: Vec<RouteAuthBoundary>,
    pub entity_flows: Vec<EntityFlow>,
    pub invariants: Vec<InvariantItem>,
    pub state_machines: Vec<StateMachine>,
    pub overlays: Vec<OverlayEntry>,
    pub health: HealthSummary,
    pub ael: Option<crate::ael::AelAuditSummary>,
    pub projections: Vec<crate::projections::ProjectionExtraction>,
}

impl_json_struct!(WorkbenchSnapshot {
    required repo_name: "repo_name",
    required repo_root: "repo_root",
    required branch: "branch",
    required revision: "revision",
    required is_dirty: "is_dirty",
    required components: "components",
    required edges: "edges",
    required cross_function_edges: "cross_function_edges",
    required effects: "effects",
    required auth_boundaries: "auth_boundaries",
    required entity_flows: "entity_flows",
    required invariants: "invariants",
    required state_machines: "state_machines",
    required overlays: "overlays",
    required health: "health",
    default ael: "ael" = None,
    default projections: "projections" = Vec::new(),
});

/// Behavioural change category in PR narrative mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BehaviorChangeCategory {
    ObservedChange,
    PredictedImpact,
    NotExercised,
}

impl_json_string_enum!(BehaviorChangeCategory {
    ObservedChange => "observed_change",
    PredictedImpact => "predicted_impact",
    NotExercised => "not_exercised",
});

/// One PR behaviour narrative card summarizing what changed and what could not be verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehaviorChangeCard {
    pub id: String,
    pub category: BehaviorChangeCategory,
    pub title: String,
    pub entry_point: String,
    pub first_divergence: String,
    pub provenance: Provenance,
    pub added_effects: Vec<String>,
    pub removed_effects: Vec<String>,
    pub affected_screens: Vec<String>,
    pub auth_warning: Option<String>,
}

impl_json_struct!(BehaviorChangeCard {
    required id: "id",
    required category: "category",
    required title: "title",
    required entry_point: "entry_point",
    required first_divergence: "first_divergence",
    required provenance: "provenance",
    required added_effects: "added_effects",
    required removed_effects: "removed_effects",
    required affected_screens: "affected_screens",
    default auth_warning: "auth_warning" = None,
});

/// Structural + behavioural architecture delta between `base` and `head` revisions (PR mode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevisionDiff {
    pub base_rev: String,
    pub head_rev: String,
    pub changed_files: Vec<String>,
    pub added_components: Vec<String>,
    pub removed_components: Vec<String>,
    pub touched_components: Vec<String>,
    pub added_edges: Vec<ArchitectureEdge>,
    pub removed_edges: Vec<ArchitectureEdge>,
    pub new_violations: Vec<ArchitectureEdge>,
    pub resolved_violations: Vec<ArchitectureEdge>,
    pub impacted_invariants: Vec<String>,
    pub impacted_state_machines: Vec<String>,
    pub touched_symbols: Vec<String>,
    pub affected_screens: Vec<String>,
    pub behavior_cards: Vec<BehaviorChangeCard>,
    pub projections: Vec<crate::projections::ProjectionComparison>,
}

impl_json_struct!(RevisionDiff {
    required base_rev: "base_rev",
    required head_rev: "head_rev",
    required changed_files: "changed_files",
    required added_components: "added_components",
    required removed_components: "removed_components",
    required touched_components: "touched_components",
    required added_edges: "added_edges",
    required removed_edges: "removed_edges",
    required new_violations: "new_violations",
    required resolved_violations: "resolved_violations",
    required impacted_invariants: "impacted_invariants",
    required impacted_state_machines: "impacted_state_machines",
    required touched_symbols: "touched_symbols",
    required affected_screens: "affected_screens",
    required behavior_cards: "behavior_cards",
    default projections: "projections" = Vec::new(),
});

/// Incremental patch streamed over a Tauri IPC Channel when files change on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphPatch {
    pub changed_paths: Vec<String>,
    pub snapshot: WorkbenchSnapshot,
}

impl_json_struct!(GraphPatch {
    required changed_paths: "changed_paths",
    required snapshot: "snapshot",
});

/// Crate error type implementing `std::error::Error + Send + Sync + 'static`.
#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<ultron_sqlite::Error> for Error {
    fn from(error: ultron_sqlite::Error) -> Self {
        Self(format!("workbench store: {error}"))
    }
}

impl From<JsonError> for Error {
    fn from(error: JsonError) -> Self {
        Self(format!("workbench json: {error}"))
    }
}

impl From<JsonParseError> for Error {
    fn from(error: JsonParseError) -> Self {
        Self(format!("workbench json: {error}"))
    }
}

impl From<JsonDecodeError> for Error {
    fn from(error: JsonDecodeError) -> Self {
        Self(format!("workbench json: {error}"))
    }
}
