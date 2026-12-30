use crate::id::PluginId;
use crate::plugin::caller::FacetError;
use crate::ports::plugins::{CompatibilityHistory, Offers, PluginManifest};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractRequirement {
    pub contract: String,
    pub required_version: u32,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Clone, Debug)]
pub struct PluginNode {
    pub manifest: PluginManifest,
    pub optional_requires: Vec<PluginId>,
    pub can_preregister: bool,
    pub offers: Offers,
    pub compatibility: Vec<CompatibilityHistory>,
    pub contract_requirements: Vec<ContractRequirement>,
}

impl PluginNode {
    pub fn from_manifest(manifest: PluginManifest) -> Self {
        Self {
            manifest,
            optional_requires: Vec::new(),
            can_preregister: true,
            offers: Offers::default(),
            compatibility: Vec::new(),
            contract_requirements: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationStage {
    Single(PluginId),
    CyclicGroup(Vec<PluginId>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivationPlan {
    pub stages: Vec<ActivationStage>,
    pub ordered_plugins: Vec<PluginId>,
    pub resolved_optional_peers: BTreeMap<PluginId, BTreeMap<PluginId, Option<PluginId>>>,
    pub preregister_groups: Vec<Vec<PluginId>>,
}

pub fn check_schema_compatibility(history: &CompatibilityHistory, requested_version: u32) -> Result<(), FacetError> {
    if requested_version < history.min_supported_version || requested_version > history.current_version {
        return Err(FacetError::SchemaIncompatible {
            contract: history.contract.clone(),
            requested: requested_version,
            min_supported: history.min_supported_version,
            current: history.current_version,
            reason: "requested contract version is outside supported compatibility window".to_owned(),
        });
    }
    if !history.versions.is_empty() && !history.versions.iter().any(|v| v.version == requested_version) {
        return Err(FacetError::SchemaIncompatible {
            contract: history.contract.clone(),
            requested: requested_version,
            min_supported: history.min_supported_version,
            current: history.current_version,
            reason: "requested contract version is absent from recorded compatibility history".to_owned(),
        });
    }
    Ok(())
}

pub fn plan_activation(nodes: &[PluginNode]) -> Result<ActivationPlan, FacetError> {
    let mut by_id: BTreeMap<PluginId, &PluginNode> = BTreeMap::new();
    for node in nodes {
        let id = node.manifest.name.clone();
        if let Some(existing) = by_id.insert(id.clone(), node) {
            return Err(FacetError::Collision {
                resource_kind: "plugin".to_owned(),
                key: id.as_str().to_owned(),
                existing_plugin: existing.manifest.name.clone(),
                incoming_plugin: id,
            });
        }
    }

    for (id, node) in &by_id {
        for peer in &node.manifest.requires {
            if !by_id.contains_key(peer) {
                return Err(FacetError::MissingPeer {
                    plugin: id.clone(),
                    missing_peer: peer.clone(),
                });
            }
        }
    }

    check_static_offer_collisions(&by_id)?;
    check_contract_requirements(&by_id)?;

    let sccs = compute_deterministic_sccs(&by_id);
    let mut plugin_to_scc: BTreeMap<PluginId, usize> = BTreeMap::new();
    for (idx, group) in sccs.iter().enumerate() {
        for id in group {
            plugin_to_scc.insert(id.clone(), idx);
        }
    }

    for group in &sccs {
        let is_cycle = group.len() > 1
            || group
                .first()
                .is_some_and(|id| by_id.get(id).is_some_and(|node| node.manifest.requires.contains(id)));
        if is_cycle {
            let any_cannot = group
                .iter()
                .any(|id| by_id.get(id).is_none_or(|node| !node.can_preregister));
            if any_cannot {
                return Err(FacetError::CyclicUnpreregisterable { cycle: group.clone() });
            }
        }
    }

    let ordered_scc_indices = topo_sort_sccs(&by_id, &sccs, &plugin_to_scc);

    let mut stages = Vec::with_capacity(ordered_scc_indices.len());
    let mut ordered_plugins = Vec::with_capacity(by_id.len());
    let mut preregister_groups = Vec::new();
    for scc_idx in ordered_scc_indices {
        let group = &sccs[scc_idx];
        if group.len() > 1 {
            preregister_groups.push(group.clone());
            ordered_plugins.extend(group.iter().cloned());
            stages.push(ActivationStage::CyclicGroup(group.clone()));
        } else if let Some(single) = group.first() {
            ordered_plugins.push(single.clone());
            stages.push(ActivationStage::Single(single.clone()));
        }
    }

    let mut resolved_optional_peers = BTreeMap::new();
    for (id, node) in &by_id {
        let mut peers = BTreeMap::new();
        for opt_peer in &node.optional_requires {
            let resolved = if by_id.contains_key(opt_peer) {
                Some(opt_peer.clone())
            } else {
                None
            };
            peers.insert(opt_peer.clone(), resolved);
        }
        resolved_optional_peers.insert(id.clone(), peers);
    }

    Ok(ActivationPlan {
        stages,
        ordered_plugins,
        resolved_optional_peers,
        preregister_groups,
    })
}

fn check_static_offer_collisions(by_id: &BTreeMap<PluginId, &PluginNode>) -> Result<(), FacetError> {
    let mut seen_capabilities: BTreeMap<(String, String), PluginId> = BTreeMap::new();
    let mut seen_routes: BTreeMap<String, PluginId> = BTreeMap::new();
    let mut seen_registries: BTreeMap<String, PluginId> = BTreeMap::new();

    for (id, node) in by_id {
        for cap in &node.offers.contracts {
            let key = (cap.contract.clone(), cap.member.clone());
            if let Some(existing) = seen_capabilities.insert(key.clone(), id.clone()) {
                return Err(FacetError::Collision {
                    resource_kind: "capability".to_owned(),
                    key: format!("{}.{}", key.0, key.1),
                    existing_plugin: existing,
                    incoming_plugin: id.clone(),
                });
            }
        }
        for route in &node.offers.routes {
            if let Some(existing) = seen_routes.insert(route.clone(), id.clone()) {
                return Err(FacetError::Collision {
                    resource_kind: "route".to_owned(),
                    key: route.clone(),
                    existing_plugin: existing,
                    incoming_plugin: id.clone(),
                });
            }
        }
        for reg in &node.offers.registries {
            if let Some(existing) = seen_registries.insert(reg.clone(), id.clone()) {
                return Err(FacetError::Collision {
                    resource_kind: "registry".to_owned(),
                    key: reg.clone(),
                    existing_plugin: existing,
                    incoming_plugin: id.clone(),
                });
            }
        }
    }
    Ok(())
}

fn check_contract_requirements(by_id: &BTreeMap<PluginId, &PluginNode>) -> Result<(), FacetError> {
    let mut histories: BTreeMap<String, (&PluginId, &CompatibilityHistory)> = BTreeMap::new();
    for (id, node) in by_id {
        for hist in &node.compatibility {
            if let Some((existing_id, _)) = histories.insert(hist.contract.clone(), (id, hist)) {
                return Err(FacetError::Collision {
                    resource_kind: "contract".to_owned(),
                    key: hist.contract.clone(),
                    existing_plugin: existing_id.clone(),
                    incoming_plugin: id.clone(),
                });
            }
        }
    }

    for node in by_id.values() {
        for req in &node.contract_requirements {
            match histories.get(&req.contract) {
                Some((_, hist)) => check_schema_compatibility(hist, req.required_version)?,
                None if req.optional => {}
                None => {
                    return Err(FacetError::OfferNotFound {
                        contract: req.contract.clone(),
                        member: "*".to_owned(),
                    });
                }
            }
        }
    }
    Ok(())
}

struct TarjanState<'a> {
    by_id: &'a BTreeMap<PluginId, &'a PluginNode>,
    index: usize,
    indices: BTreeMap<PluginId, usize>,
    lowlink: BTreeMap<PluginId, usize>,
    on_stack: BTreeSet<PluginId>,
    stack: Vec<PluginId>,
    sccs: Vec<Vec<PluginId>>,
}

impl<'a> TarjanState<'a> {
    fn strongconnect(&mut self, v: PluginId) {
        let v_idx = self.index;
        self.index += 1;
        self.indices.insert(v.clone(), v_idx);
        self.lowlink.insert(v.clone(), v_idx);
        self.stack.push(v.clone());
        self.on_stack.insert(v.clone());

        let mut deps: Vec<PluginId> = self.by_id.get(&v).map_or_default(|node| node.manifest.requires.clone());
        deps.sort();

        for w in deps {
            if !self.indices.contains_key(&w) {
                self.strongconnect(w.clone());
                let low_v = self.lowlink.get(&v).copied().unwrap_or(usize::MAX);
                let low_w = self.lowlink.get(&w).copied().unwrap_or(usize::MAX);
                self.lowlink.insert(v.clone(), low_v.min(low_w));
            } else if self.on_stack.contains(&w) {
                let low_v = self.lowlink.get(&v).copied().unwrap_or(usize::MAX);
                let idx_w = self.indices.get(&w).copied().unwrap_or(usize::MAX);
                self.lowlink.insert(v.clone(), low_v.min(idx_w));
            }
        }

        if self.lowlink.get(&v) == self.indices.get(&v) {
            let mut component = Vec::new();
            while let Some(w) = self.stack.pop() {
                self.on_stack.remove(&w);
                let done = w == v;
                component.push(w);
                if done {
                    break;
                }
            }
            component.sort();
            self.sccs.push(component);
        }
    }
}

fn compute_deterministic_sccs(by_id: &BTreeMap<PluginId, &PluginNode>) -> Vec<Vec<PluginId>> {
    let mut state = TarjanState {
        by_id,
        index: 0,
        indices: BTreeMap::new(),
        lowlink: BTreeMap::new(),
        on_stack: BTreeSet::new(),
        stack: Vec::new(),
        sccs: Vec::new(),
    };
    let keys: Vec<PluginId> = by_id.keys().cloned().collect();
    for id in keys {
        if !state.indices.contains_key(&id) {
            state.strongconnect(id);
        }
    }
    state.sccs.sort();
    state.sccs
}

fn is_reachable(start: usize, target: usize, adj: &[BTreeSet<usize>]) -> bool {
    let mut visited = vec![false; adj.len()];
    let mut stack = vec![start];
    while let Some(node) = stack.pop() {
        if node == target {
            return true;
        }
        if visited[node] {
            continue;
        }
        visited[node] = true;
        for &next in &adj[node] {
            if !visited[next] {
                stack.push(next);
            }
        }
    }
    false
}

fn topo_sort_sccs(
    by_id: &BTreeMap<PluginId, &PluginNode>,
    sccs: &[Vec<PluginId>],
    plugin_to_scc: &BTreeMap<PluginId, usize>,
) -> Vec<usize> {
    let n = sccs.len();
    let mut in_degree = vec![0usize; n];
    let mut dependents: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];

    for (id, node) in by_id {
        let Some(&from_scc) = plugin_to_scc.get(id) else {
            continue;
        };
        for dep in &node.manifest.requires {
            let Some(&dep_scc) = plugin_to_scc.get(dep) else {
                continue;
            };
            if dep_scc != from_scc && dependents[dep_scc].insert(from_scc) {
                in_degree[from_scc] += 1;
            }
        }
    }

    // Order active optional peers before consumers whenever it does not introduce a cycle.
    for (id, node) in by_id {
        let Some(&from_scc) = plugin_to_scc.get(id) else {
            continue;
        };
        for opt_dep in &node.optional_requires {
            let Some(&dep_scc) = plugin_to_scc.get(opt_dep) else {
                continue;
            };
            if dep_scc != from_scc
                && !dependents[dep_scc].contains(&from_scc)
                && !is_reachable(from_scc, dep_scc, &dependents)
                && dependents[dep_scc].insert(from_scc)
            {
                in_degree[from_scc] += 1;
            }
        }
    }

    let mut ready: BTreeSet<(String, usize)> = BTreeSet::new();
    for (idx, deg) in in_degree.iter().enumerate() {
        if *deg == 0 {
            let key = sccs[idx].first().map_or_default(|p| p.as_str().to_owned());
            ready.insert((key, idx));
        }
    }

    let mut ordered = Vec::with_capacity(n);
    while let Some(first) = ready.pop_first() {
        let u = first.1;
        ordered.push(u);
        for &v in &dependents[u] {
            in_degree[v] = in_degree[v].saturating_sub(1);
            if in_degree[v] == 0 {
                let key = sccs[v].first().map_or_default(|p| p.as_str().to_owned());
                ready.insert((key, v));
            }
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::plugins::{CompatibilityVersion, PluginDefault, PluginOrigin};

    fn mk_node(name: &str, requires: &[&str], optional_requires: &[&str], can_preregister: bool) -> PluginNode {
        PluginNode {
            manifest: PluginManifest {
                name: name.parse().unwrap(),
                version: "1.0.2".to_owned(),
                title: name.to_owned(),
                description: "test".to_owned(),
                icon: None,
                requires: requires.iter().map(|r| r.parse().unwrap()).collect(),
                default: PluginDefault::On,
                origin: Some(PluginOrigin::Earendil),
            },
            optional_requires: optional_requires.iter().map(|r| r.parse().unwrap()).collect(),
            can_preregister,
            offers: Offers::default(),
            compatibility: Vec::new(),
            contract_requirements: Vec::new(),
        }
    }

    #[test]
    fn cyclic_chrome_things_preregisters_atomically_and_optional_radius_resolves_cleanly() {
        let chrome = mk_node("pi.chrome", &["pi.things"], &["radius"], true);
        let things = mk_node("pi.things", &["pi.chrome"], &[], true);
        let app = mk_node("pi.control", &["pi.chrome"], &["radius"], true);

        let plan = plan_activation(&[app, things, chrome]).unwrap();
        assert_eq!(plan.preregister_groups.len(), 1);
        assert_eq!(
            plan.preregister_groups[0],
            vec![
                "pi.chrome".parse::<PluginId>().unwrap(),
                "pi.things".parse::<PluginId>().unwrap(),
            ]
        );
        assert_eq!(
            plan.stages,
            vec![
                ActivationStage::CyclicGroup(vec!["pi.chrome".parse().unwrap(), "pi.things".parse().unwrap(),]),
                ActivationStage::Single("pi.control".parse().unwrap()),
            ]
        );
        let chrome_id: PluginId = "pi.chrome".parse().unwrap();
        let radius_id: PluginId = "radius".parse().unwrap();
        assert_eq!(plan.resolved_optional_peers[&chrome_id][&radius_id], None);
    }

    #[test]
    fn unpreregisterable_cycle_and_incompatible_schema_fail_cleanly() {
        let a = mk_node("acme.a", &["acme.b"], &[], true);
        let b = mk_node("acme.b", &["acme.a"], &[], false);
        assert!(matches!(
            plan_activation(&[a, b]),
            Err(FacetError::CyclicUnpreregisterable { .. })
        ));

        let mut provider = mk_node("acme.provider", &[], &[], true);
        provider.compatibility.push(CompatibilityHistory {
            contract: "acme.store".to_owned(),
            current_version: 3,
            min_supported_version: 2,
            versions: vec![
                CompatibilityVersion {
                    version: 2,
                    fingerprint: "fp2".to_owned(),
                    changes: Vec::new(),
                    grants: Vec::new(),
                    members: Vec::new(),
                },
                CompatibilityVersion {
                    version: 3,
                    fingerprint: "fp3".to_owned(),
                    changes: Vec::new(),
                    grants: Vec::new(),
                    members: Vec::new(),
                },
            ],
        });
        let mut consumer = mk_node("acme.consumer", &["acme.provider"], &[], true);
        consumer.contract_requirements.push(ContractRequirement {
            contract: "acme.store".to_owned(),
            required_version: 1,
            optional: false,
        });
        assert!(matches!(
            plan_activation(&[provider, consumer]),
            Err(FacetError::SchemaIncompatible { .. })
        ));
    }
}
