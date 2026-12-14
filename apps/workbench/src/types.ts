export type ArchLayer =
  | "ui"
  | "cli"
  | "api_flow"
  | "domain_fsm"
  | "storage_infra"
  | "cross_cutting";

export type EdgeStatus = "convergent" | "divergent" | "absent" | "discovered";

export type Provenance = "observed" | "resolved" | "declared" | "heuristic";

export type OverlayKind = "ui_screenshot" | "blueprint_svg" | "backend_flow" | "cli_snapshot";

export type CaptureMode = "ui_preview" | "behavior_replay";

export interface SideEffect {
  kind: string;
  target: string;
  component_id: string;
  file: string;
  line: number;
  provenance: Provenance;
}

export interface RouteAuthBoundary {
  route: string;
  method: string;
  handler: string;
  component_id: string;
  guards: string[];
  protected: boolean;
  file: string;
  line: number;
}

export interface EntityFlow {
  name: string;
  schema_files: string[];
  backend_files: string[];
  frontend_files: string[];
  screens: string[];
}

export type VerificationTier = "proven" | "tested" | "code_enforced" | "inferred";

export type InvariantStatus = "passing" | "impacted" | "violated" | "unverified";

export interface SymbolEntry {
  id: string;
  name: string;
  kind: string;
  file: string;
  line: number;
  end_line: number;
  parent: string | null;
  blob_sha: string;
}

export interface FunctionEdge {
  id: string;
  source: string;
  target: string;
  caller_name: string;
  callee_name: string;
  file: string;
  line: number;
}

export interface ComponentNode {
  id: string;
  name: string;
  layer: ArchLayer;
  description: string;
  root_path: string;
  file_paths: string[];
  symbols: SymbolEntry[];
  function_edges: FunctionEdge[];
  uses: string[];
  forbids: string[];
  used_by: string[];
  violation_count: number;
  overlay_kinds: OverlayKind[];
}

export interface ArchitectureEdge {
  id: string;
  source: string;
  target: string;
  status: EdgeStatus;
  provenance: Provenance;
  label: string;
  evidence_files: string[];
}

export interface StateTransition {
  from: string;
  to: string;
  event: string;
  guard: string | null;
  file: string;
  line: number;
}

export interface StateMachine {
  id: string;
  component_id: string;
  name: string;
  tier: VerificationTier;
  states: string[];
  transitions: StateTransition[];
  anchor_file: string;
  anchor_line: number;
}

export interface InvariantItem {
  id: string;
  component_ids: string[];
  title: string;
  description: string;
  tier: VerificationTier;
  status: InvariantStatus;
  anchor_file: string;
  anchor_line: number;
  check_command: string | null;
}

export interface UiBoundingBox {
  x: number;
  y: number;
  width: number;
  height: number;
  relation: string;
  selector: string | null;
}

export interface FlowStep {
  kind: string;
  label: string;
  file: string;
  line: number;
}

export interface OverlayEntry {
  id: string;
  component_id: string;
  symbol_id: string | null;
  blob_sha: string;
  kind: OverlayKind;
  provenance: Provenance;
  capture_mode: CaptureMode | null;
  stubbed_deps: string[];
  title: string;
  route_or_command: string;
  asset_path: string | null;
  bboxes: UiBoundingBox[];
  flow_steps: FlowStep[];
  cli_flags: string[];
  stale: boolean;
}

export interface HealthSummary {
  all_checks_pass: boolean;
  component_count: number;
  edge_count: number;
  violation_count: number;
  cycle_count: number;
  invariant_count: number;
  state_machine_count: number;
  overlay_count: number;
  cycles: string[][];
}

export interface CrossFunctionEdge {
  id: string;
  source_component: string;
  source_symbol_id: string;
  target_component: string;
  target_symbol_id: string;
  provenance: Provenance;
  label: string;
  kind: string;
}

export interface BehaviorChangeCard {
  id: string;
  category: "observed_change" | "predicted_impact" | "not_exercised";
  title: string;
  entry_point: string;
  first_divergence: string;
  provenance: Provenance;
  added_effects: string[];
  removed_effects: string[];
  affected_screens: string[];
  auth_warning: string | null;
}

export interface WorkbenchSnapshot {
  repo_name: string;
  repo_root: string;
  branch: string;
  revision: string;
  is_dirty: boolean;
  components: ComponentNode[];
  edges: ArchitectureEdge[];
  cross_function_edges: CrossFunctionEdge[];
  effects: SideEffect[];
  auth_boundaries: RouteAuthBoundary[];
  entity_flows: EntityFlow[];
  invariants: InvariantItem[];
  state_machines: StateMachine[];
  overlays: OverlayEntry[];
  health: HealthSummary;
  ael?: AelAuditSummary | null;
  projections?: ProjectionExtraction[];
}

export type AelPillar = "intent" | "architecture" | "reasoning";

export type AelEntityKind =
  | "invariant"
  | "constraint"
  | "requirement"
  | "assumption"
  | "measure"
  | "component"
  | "state"
  | "interface"
  | "operation"
  | "flow"
  | "config"
  | "decision"
  | "tradeoff";

export interface AelRef {
  kind: string;
  id: string;
  member?: string | null;
}

export interface AelUseRule {
  target: AelRef;
  purpose: string;
  via: AelRef[];
}

export interface AelForbidRule {
  target: AelRef;
  reason: string;
}

export interface AelGlobBind {
  pattern: string;
  purpose: string;
}

export interface AelSymbolBind {
  symbol: string;
  file: string;
}

export interface AelCodeBinding {
  target: AelRef;
  owns: AelGlobBind[];
  code: AelSymbolBind[];
  verified_by: string[];
}

export interface AelEntity {
  id: string;
  kind: AelEntityKind;
  pillar: AelPillar;
  title: string;
  category?: string | null;
  statement: string;
  description: string;
  rationale: string;
  scope: AelRef[];
  governs: AelRef[];
  assumes: AelRef[];
  implements: AelRef[];
  uses: AelUseRule[];
  forbids: AelForbidRule[];
  when_conditions: string[];
}

export type AelDiagnosticKind =
  | "unowned_file"
  | "dangling_ref"
  | "contradictory_boundary"
  | "missing_binding_target"
  | "unverified_invariant"
  | "cli_rule";

export interface AelDiagnostic {
  kind: AelDiagnosticKind;
  severity: string;
  entity_id: string | null;
  path: string | null;
  message: string;
  rule?: string | null;
  line?: number | null;
  fix_in_code?: string | null;
  escalate_hint?: string | null;
  doc?: string | null;
}

export interface AelFileContract {
  path: string;
  available: boolean;
  owners: string[];
  forbids: string[];
  invariants: string[];
  verifiers: string[];
  raw_markdown: string;
  error?: string | null;
}

export interface AelAuditSummary {
  spec_present: boolean;
  spec_path: string;
  engine?: string;
  cli_available?: boolean;
  cli_version?: string | null;
  lock_status?: string | null;
  coverage_label?: string | null;
  spec_files?: string[];
  entity_counts: Record<string, number>;
  owned_files: number;
  total_files: number;
  unowned_files: string[];
  owned_public_symbols: number;
  total_public_symbols: number;
  diagnostics: AelDiagnostic[];
  entities: AelEntity[];
  bindings: AelCodeBinding[];
  raw_source: string;
}

export type ProjectionKind =
  | "architecture"
  | "public_api"
  | "ael_spec"
  | "state_and_flows"
  | "ci_and_verify";

export interface ProjectionEntity {
  id: string;
  kind: string;
  label: string;
  group: string;
  file: string | null;
  line: number | null;
  properties: Record<string, string>;
}

export interface ProjectionRelation {
  id: string;
  source: string;
  target: string;
  kind: string;
  label: string;
  properties: Record<string, string>;
}

export interface ProjectionExtraction {
  kind: ProjectionKind;
  title: string;
  description: string;
  revision: string;
  entities: ProjectionEntity[];
  relations: ProjectionRelation[];
}

export type DeltaStatus =
  | { type: "unchanged" }
  | { type: "added" }
  | { type: "removed" }
  | { type: "modified" }
  | { type: "renamed"; previous_id: string };

export interface FieldDiff {
  field: string;
  before: string | null;
  after: string | null;
}

export interface ProjectionEntityDelta {
  id: string;
  kind: string;
  label: string;
  group: string;
  status: DeltaStatus;
  before: ProjectionEntity | null;
  after: ProjectionEntity | null;
  what_changed: FieldDiff[];
}

export type RelationDeltaStatus = "added" | "removed" | "unchanged";

export interface ProjectionRelationDelta {
  id: string;
  source: string;
  target: string;
  kind: string;
  label: string;
  status: RelationDeltaStatus;
  before: ProjectionRelation | null;
  after: ProjectionRelation | null;
  what_changed: FieldDiff[];
}

export interface ProjectionRuleVerdict {
  rule_id: string;
  title: string;
  passed: boolean;
  severity: string;
  message: string;
  affected_ids: string[];
}

export interface ProjectionDeltaSummary {
  added: number;
  removed: number;
  modified: number;
  renamed: number;
  unchanged: number;
  added_relations: number;
  removed_relations: number;
}

export interface ProjectionComparison {
  kind: ProjectionKind;
  title: string;
  description: string;
  base_rev: string;
  head_rev: string;
  entities: ProjectionEntityDelta[];
  relations: ProjectionRelationDelta[];
  rules: ProjectionRuleVerdict[];
  summary: ProjectionDeltaSummary;
}

export interface RevisionDiff {
  base_rev: string;
  head_rev: string;
  changed_files: string[];
  added_components: string[];
  removed_components: string[];
  touched_components: string[];
  added_edges: ArchitectureEdge[];
  removed_edges: ArchitectureEdge[];
  new_violations: ArchitectureEdge[];
  resolved_violations: ArchitectureEdge[];
  impacted_invariants: string[];
  impacted_state_machines: string[];
  touched_symbols: string[];
  affected_screens: string[];
  behavior_cards: BehaviorChangeCard[];
  projections?: ProjectionComparison[];
}

export interface GraphPatch {
  changed_paths: string[];
  snapshot: WorkbenchSnapshot;
}

export type TopTab =
  | "overview"
  | "document"
  | "system_map"
  | "health_check"
  | "revision_diff"
  | "agent_brief";

export const LAYER_META: Record<ArchLayer, { label: string; altitude: number; color: string }> = {
  ui: { label: "UI Layer", altitude: 5, color: "#7aa2f7" },
  cli: { label: "CLI Layer", altitude: 4, color: "#a78bfa" },
  api_flow: { label: "API & Flows", altitude: 3, color: "#38bdf8" },
  domain_fsm: { label: "Domain & State", altitude: 2, color: "#e8e4dc" },
  cross_cutting: { label: "Cross-cutting", altitude: 1, color: "#9c968c" },
  storage_infra: { label: "Storage & Infra", altitude: 0, color: "#7dc991" },
};
