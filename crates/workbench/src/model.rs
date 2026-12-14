//! Serializable domain models for the Ultron Architecture Workbench.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Discrete architectural stratum used for both 2D grouping and 2.5D stacked planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchLayer {
    Ui,
    Cli,
    ApiFlow,
    DomainFsm,
    StorageInfra,
    CrossCutting,
}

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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// Honest evidence basis for any edge, overlay, or behavioral claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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

/// Code-to-reality overlay category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    UiScreenshot,
    BlueprintSvg,
    BackendFlow,
    CliSnapshot,
}

/// Explicit capture mode separating stubbed UI previews from truthful backend replays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureMode {
    UiPreview,
    BehaviorReplay,
}

/// Side effect performed by a function or module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideEffect {
    pub kind: String,
    pub target: String,
    pub component_id: String,
    pub file: String,
    pub line: i64,
    pub provenance: Provenance,
}

/// Auth/middleware guard chain on an HTTP or RPC entry point.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// End-to-end domain entity tracked from schema/table through backend and frontend UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityFlow {
    pub name: String,
    pub schema_files: Vec<String>,
    pub backend_files: Vec<String>,
    pub frontend_files: Vec<String>,
    pub screens: Vec<String>,
}

/// Trust/verification tier for an architectural invariant or state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationTier {
    Proven,
    Tested,
    CodeEnforced,
    Inferred,
}

/// Current pass/stale/violation status of an invariant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InvariantStatus {
    Passing,
    Impacted,
    Violated,
    Unverified,
}

/// A code symbol indexed inside a component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// A function-to-function call edge inside a component (powers the "Inside Module" function graph).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub caller_name: String,
    pub callee_name: String,
    pub file: String,
    pub line: i64,
}

/// A high-level architectural component (crate, package, or module group).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// A directed dependency or forbidden boundary between two components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchitectureEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub status: EdgeStatus,
    pub provenance: Provenance,
    pub label: String,
    pub evidence_files: Vec<String>,
}

/// One transition edge inside an extracted state machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateTransition {
    pub from: String,
    pub to: String,
    pub event: String,
    pub guard: Option<String>,
    pub file: String,
    pub line: i64,
}

/// An extracted or anchored state machine tied to a component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// An architectural or behavioral invariant tied to one or more components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// Bounding box for a highlighted UI element inside a captured screenshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiBoundingBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub relation: String,
    pub selector: Option<String>,
}

/// Step in a backend request flow overlay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStep {
    pub kind: String,
    pub label: String,
    pub file: String,
    pub line: i64,
}

/// A code-to-reality overlay artifact mapped to a symbol or component.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

/// Top-bar health check summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// A direct cross-container wire from a specific function box in one module to a function box in another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// Complete workbench snapshot served to the Tauri UI and CLI JSON output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub ael: Option<crate::ael::AelAuditSummary>,
    #[serde(default)]
    pub projections: Vec<crate::projections::ProjectionExtraction>,
}

/// Behavioural change category in PR narrative mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehaviorChangeCategory {
    ObservedChange,
    PredictedImpact,
    NotExercised,
}

/// One PR behaviour narrative card summarizing what changed and what could not be verified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

/// Structural + behavioural architecture delta between `base` and `head` revisions (PR mode).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    #[serde(default)]
    pub projections: Vec<crate::projections::ProjectionComparison>,
}

/// Incremental patch streamed over a Tauri IPC Channel when files change on disk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphPatch {
    pub changed_paths: Vec<String>,
    pub snapshot: WorkbenchSnapshot,
}

/// Crate error type implementing `std::error::Error + Send + Sync + 'static`.
#[derive(Debug)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self(format!("workbench store: {error}"))
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self(format!("workbench json: {error}"))
    }
}

impl From<toml::de::Error> for Error {
    fn from(error: toml::de::Error) -> Self {
        Self(format!("architecture.toml parse: {error}"))
    }
}

impl From<toml::ser::Error> for Error {
    fn from(error: toml::ser::Error) -> Self {
        Self(format!("architecture.toml encode: {error}"))
    }
}
