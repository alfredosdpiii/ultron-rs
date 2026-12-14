//! Software Reflexion Model verification: compares prescriptive rules against discovered code edges.

use std::collections::{BTreeMap, BTreeSet};

use crate::discover::DiscoveredGraph;
use crate::model::{ArchitectureEdge, ComponentNode, EdgeStatus, HealthSummary, OverlayEntry, OverlayKind, Provenance};
use crate::spec::ArchitectureSpec;

/// Output of applying Reflexion boundary rules to a discovered graph.
pub struct ReflexionResult {
    pub components: Vec<ComponentNode>,
    pub edges: Vec<ArchitectureEdge>,
    pub cycles: Vec<Vec<String>>,
}

/// Evaluates `spec` against `graph`, classifying every edge as Convergent, Divergent, Absent, or Discovered.
#[must_use]
pub fn evaluate(
    graph: &DiscoveredGraph,
    spec: Option<&ArchitectureSpec>,
    overlays: &[OverlayEntry],
) -> ReflexionResult {
    let mut declared_uses: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut declared_forbids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut cross_cutting: BTreeSet<String> = BTreeSet::new();
    let strict = spec.is_some_and(|s| s.strict_boundaries);

    if let Some(spec) = spec {
        for cc in &spec.cross_cutting {
            cross_cutting.insert(cc.clone());
        }
        for rule in &spec.components {
            declared_uses
                .entry(rule.id.clone())
                .or_default()
                .extend(rule.uses.iter().cloned());
            declared_forbids
                .entry(rule.id.clone())
                .or_default()
                .extend(rule.forbids.iter().cloned());
        }
    }

    let mut edges = Vec::new();
    let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut violation_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut uses_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut used_by_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for ((src, dst), evidence) in &graph.raw_edges {
        seen_pairs.insert((src.clone(), dst.clone()));
        let is_forbidden = declared_forbids.get(src).is_some_and(|set| set.contains(dst));
        let is_declared_use = declared_uses.get(src).is_some_and(|set| set.contains(dst));
        let is_cross_cutting = cross_cutting.contains(dst);

        let status = if is_forbidden || (strict && !is_declared_use && !is_cross_cutting) {
            *violation_counts.entry(src.clone()).or_insert(0) += 1;
            EdgeStatus::Divergent
        } else if is_declared_use || is_cross_cutting {
            EdgeStatus::Convergent
        } else {
            EdgeStatus::Discovered
        };

        uses_map.entry(src.clone()).or_default().insert(dst.clone());
        used_by_map.entry(dst.clone()).or_default().insert(src.clone());

        let label = match status {
            EdgeStatus::Divergent => "forbids".to_string(),
            EdgeStatus::Convergent | EdgeStatus::Discovered => "uses".to_string(),
            EdgeStatus::Absent => "absent".to_string(),
        };

        edges.push(ArchitectureEdge {
            id: format!("{src}->{dst}"),
            source: src.clone(),
            target: dst.clone(),
            status,
            provenance: if is_declared_use || is_forbidden {
                Provenance::Declared
            } else {
                Provenance::Resolved
            },
            label,
            evidence_files: evidence.iter().cloned().collect(),
        });
    }

    for (src, targets) in &declared_uses {
        for dst in targets {
            if !seen_pairs.contains(&(src.clone(), dst.clone())) {
                edges.push(ArchitectureEdge {
                    id: format!("{src}->{dst}:absent"),
                    source: src.clone(),
                    target: dst.clone(),
                    status: EdgeStatus::Absent,
                    provenance: Provenance::Declared,
                    label: "absent".to_string(),
                    evidence_files: Vec::new(),
                });
            }
        }
    }

    for (src, targets) in &declared_forbids {
        for dst in targets {
            if !seen_pairs.contains(&(src.clone(), dst.clone())) {
                edges.push(ArchitectureEdge {
                    id: format!("{src}->{dst}:forbids"),
                    source: src.clone(),
                    target: dst.clone(),
                    status: EdgeStatus::Convergent,
                    provenance: Provenance::Declared,
                    label: "forbids (verified)".to_string(),
                    evidence_files: Vec::new(),
                });
            }
        }
    }

    let mut overlay_kinds_by_comp: BTreeMap<String, BTreeSet<OverlayKind>> = BTreeMap::new();
    for ov in overlays {
        overlay_kinds_by_comp
            .entry(ov.component_id.clone())
            .or_default()
            .insert(ov.kind);
    }

    let components: Vec<ComponentNode> = graph
        .components
        .values()
        .filter(|comp| !comp.file_paths.is_empty())
        .map(|comp| ComponentNode {
            id: comp.id.clone(),
            name: comp.name.clone(),
            layer: comp.layer,
            description: comp.description.clone(),
            root_path: comp.root_path.clone(),
            file_paths: comp.file_paths.clone(),
            symbols: comp.symbols.clone(),
            function_edges: comp.function_edges.clone(),
            uses: uses_map.get(&comp.id).map_or_default(|s| s.iter().cloned().collect()),
            forbids: declared_forbids
                .get(&comp.id)
                .map_or_default(|s| s.iter().cloned().collect()),
            used_by: used_by_map
                .get(&comp.id)
                .map_or_default(|s| s.iter().cloned().collect()),
            violation_count: violation_counts.get(&comp.id).copied().unwrap_or(0),
            overlay_kinds: overlay_kinds_by_comp
                .get(&comp.id)
                .map_or_default(|s| s.iter().copied().collect()),
        })
        .collect();

    let cycles = detect_cycles(&uses_map);

    ReflexionResult {
        components,
        edges,
        cycles,
    }
}

/// Builds the top-bar [`HealthSummary`] from the evaluated graph and invariants.
#[must_use]
pub fn summarize_health(
    result: &ReflexionResult,
    invariant_count: usize,
    state_machine_count: usize,
    overlay_count: usize,
) -> HealthSummary {
    let violation_count = result
        .edges
        .iter()
        .filter(|edge| edge.status == EdgeStatus::Divergent)
        .count();
    let cycle_count = result.cycles.len();
    HealthSummary {
        all_checks_pass: violation_count == 0 && cycle_count == 0,
        component_count: result.components.len(),
        edge_count: result.edges.len(),
        violation_count,
        cycle_count,
        invariant_count,
        state_machine_count,
        overlay_count,
        cycles: result.cycles.clone(),
    }
}

fn detect_cycles(adj: &BTreeMap<String, BTreeSet<String>>) -> Vec<Vec<String>> {
    let mut visited = BTreeSet::new();
    let mut stack = Vec::new();
    let mut on_stack = BTreeSet::new();
    let mut cycles = Vec::new();

    for node in adj.keys() {
        if !visited.contains(node) {
            dfs_cycles(node, adj, &mut visited, &mut stack, &mut on_stack, &mut cycles);
        }
    }
    cycles
}

fn dfs_cycles(
    node: &str,
    adj: &BTreeMap<String, BTreeSet<String>>,
    visited: &mut BTreeSet<String>,
    stack: &mut Vec<String>,
    on_stack: &mut BTreeSet<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    visited.insert(node.to_string());
    stack.push(node.to_string());
    on_stack.insert(node.to_string());

    if let Some(neighbors) = adj.get(node) {
        for next in neighbors {
            if !visited.contains(next) {
                dfs_cycles(next, adj, visited, stack, on_stack, cycles);
            } else if on_stack.contains(next)
                && let Some(pos) = stack.iter().position(|item| item == next)
                && cycles.len() < 16
            {
                let mut cycle = stack[pos..].to_vec();
                cycle.push(next.clone());
                cycles.push(cycle);
            }
        }
    }

    stack.pop();
    on_stack.remove(node);
}
