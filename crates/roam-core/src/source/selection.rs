use crate::source::ledger::PluginDiscoveryEntry;
use crate::source::policy::DevicePluginPolicy;
use crate::source::spec::{SourceKey, SourceKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum SelectionVerdict {
    Chosen,
    Shadowed { by: String },
    PolicyRefused { reason: String },
    BadManifest { reason: String },
    ReservedName,
    DuplicateName,
    MissingDependency { dep: String },
    IncompatibleApi { found: u32, supported: u32 },
    Cycle { chain: Vec<String> },
    PathEscape { path: String },
    Disabled,
}

impl SelectionVerdict {
    pub const fn is_active(&self) -> bool {
        matches!(self, Self::Chosen)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidatePlugin {
    pub source_key: SourceKey,
    pub source_kind: SourceKind,
    pub source_order: u64,
    pub builtin: bool,
    pub entry: PluginDiscoveryEntry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_error: Option<SelectionVerdict>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedPluginReport {
    pub name: String,
    pub version: String,
    pub source_key: SourceKey,
    pub verdict: SelectionVerdict,
    pub enabled: bool,
    pub always_on: bool,
    pub base_required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionReport {
    pub plugins: Vec<SelectedPluginReport>,
    pub active_order: Vec<String>,
}

pub fn evaluate_selection(
    candidates: &[CandidatePlugin],
    policy: &DevicePluginPolicy,
    switches: &BTreeMap<String, bool>,
    supported_api_version: u32,
) -> SelectionReport {
    let mut ordered: Vec<&CandidatePlugin> = candidates.iter().collect();
    ordered.sort_by(|a, b| {
        a.source_order
            .cmp(&b.source_order)
            .then_with(|| a.source_key.cmp(&b.source_key))
            .then_with(|| a.entry.name.cmp(&b.entry.name))
    });

    let mut screener = CandidateScreener::new(policy, switches, supported_api_version);
    let initial_verdicts: Vec<Option<SelectionVerdict>> = ordered
        .iter()
        .enumerate()
        .map(|(idx, cand)| screener.screen(idx, cand, &ordered))
        .collect();

    let deps: BTreeMap<String, Vec<String>> = screener
        .winners
        .iter()
        .map(|(name, idx)| (name.clone(), ordered[*idx].entry.requires.clone()))
        .collect();
    let (active_order, blocked) = solve_dependency_graph(&deps);

    let plugins = ordered
        .iter()
        .enumerate()
        .map(|(idx, cand)| {
            let verdict = initial_verdicts[idx]
                .clone()
                .or_else(|| blocked.get(&cand.entry.name).cloned())
                .unwrap_or(SelectionVerdict::Chosen);
            SelectedPluginReport {
                name: cand.entry.name.clone(),
                version: cand.entry.version.clone(),
                source_key: cand.source_key.clone(),
                verdict,
                enabled: is_plugin_enabled(cand, policy, switches),
                always_on: policy.always_on.contains(&cand.entry.name) || cand.entry.always_on,
                base_required: policy.base_required.contains(&cand.entry.name) || cand.entry.base_required,
            }
        })
        .collect();

    SelectionReport { plugins, active_order }
}

struct CandidateScreener<'a> {
    policy: &'a DevicePluginPolicy,
    switches: &'a BTreeMap<String, bool>,
    supported_api: u32,
    per_source_seen: BTreeSet<(String, String)>,
    winners: BTreeMap<String, usize>,
}

impl<'a> CandidateScreener<'a> {
    fn new(policy: &'a DevicePluginPolicy, switches: &'a BTreeMap<String, bool>, supported_api: u32) -> Self {
        Self {
            policy,
            switches,
            supported_api,
            per_source_seen: BTreeSet::new(),
            winners: BTreeMap::new(),
        }
    }

    fn screen(&mut self, idx: usize, cand: &CandidatePlugin, ordered: &[&CandidatePlugin]) -> Option<SelectionVerdict> {
        if let Some(pre) = &cand.pre_error {
            return Some(pre.clone());
        }
        if !cand.builtin && cand.entry.name.starts_with("pi.") {
            return Some(SelectionVerdict::ReservedName);
        }
        if cand.entry.api_version != self.supported_api {
            return Some(SelectionVerdict::IncompatibleApi {
                found: cand.entry.api_version,
                supported: self.supported_api,
            });
        }
        if let Err(reason) = self.policy.admits_source(&cand.source_kind, &cand.source_key) {
            return Some(SelectionVerdict::PolicyRefused { reason });
        }
        if let Err(reason) = self.policy.admits_plugin(&cand.entry.name) {
            return Some(SelectionVerdict::PolicyRefused { reason });
        }
        if !self
            .per_source_seen
            .insert((cand.source_key.as_str().to_owned(), cand.entry.name.clone()))
        {
            return Some(SelectionVerdict::DuplicateName);
        }
        if let Some(&winner_idx) = self.winners.get(&cand.entry.name) {
            return Some(SelectionVerdict::Shadowed {
                by: ordered[winner_idx].source_key.as_str().to_owned(),
            });
        }
        if !is_plugin_enabled(cand, self.policy, self.switches) {
            return Some(SelectionVerdict::Disabled);
        }
        self.winners.insert(cand.entry.name.clone(), idx);
        None
    }
}

fn is_plugin_enabled(cand: &CandidatePlugin, policy: &DevicePluginPolicy, switches: &BTreeMap<String, bool>) -> bool {
    policy.is_required_on(&cand.entry.name, Some(&cand.entry))
        || switches
            .get(&cand.entry.name)
            .copied()
            .unwrap_or(cand.entry.default_enabled)
}

/// Solves dependency ordering via Kahn's algorithm, separating active plugins from missing-dep and cyclic nodes.
pub fn solve_dependency_graph(
    deps: &BTreeMap<String, Vec<String>>,
) -> (Vec<String>, BTreeMap<String, SelectionVerdict>) {
    let mut solver = DepGraphSolver::build(deps);
    let active_order = solver.drain_kahn();
    solver.classify_remaining(deps, &active_order);
    (active_order, solver.blocked)
}

struct DepGraphSolver {
    blocked: BTreeMap<String, SelectionVerdict>,
    in_degree: BTreeMap<String, usize>,
    dependents: BTreeMap<String, Vec<String>>,
}

impl DepGraphSolver {
    fn build(deps: &BTreeMap<String, Vec<String>>) -> Self {
        let mut solver = Self {
            blocked: BTreeMap::new(),
            in_degree: BTreeMap::new(),
            dependents: BTreeMap::new(),
        };
        for (name, reqs) in deps {
            if let Some(missing) = reqs.iter().find(|d| !deps.contains_key(*d)) {
                solver.blocked.insert(
                    name.clone(),
                    SelectionVerdict::MissingDependency { dep: missing.clone() },
                );
                continue;
            }
            solver.in_degree.insert(name.clone(), reqs.len());
            for dep in reqs {
                solver.dependents.entry(dep.clone()).or_default().push(name.clone());
            }
        }
        solver
    }

    fn drain_kahn(&mut self) -> Vec<String> {
        let mut queue: VecDeque<String> = self
            .in_degree
            .iter()
            .filter(|(_, deg)| **deg == 0)
            .map(|(name, _)| name.clone())
            .collect();
        let mut active_order = Vec::new();
        while let Some(node) = queue.pop_front() {
            active_order.push(node.clone());
            let Some(children) = self.dependents.get(&node) else {
                continue;
            };
            for child in children {
                let deg = self.in_degree.entry(child.clone()).or_insert(0);
                *deg = deg.saturating_sub(1);
                if *deg == 0 {
                    queue.push_back(child.clone());
                }
            }
        }
        active_order
    }

    fn classify_remaining(&mut self, deps: &BTreeMap<String, Vec<String>>, active_order: &[String]) {
        let active_set: BTreeSet<&str> = active_order.iter().map(String::as_str).collect();
        for (name, reqs) in deps {
            if active_set.contains(name.as_str()) || self.blocked.contains_key(name) {
                continue;
            }
            if let Some(missing) = reqs.iter().find(|d| self.blocked.contains_key(*d)) {
                self.blocked.insert(
                    name.clone(),
                    SelectionVerdict::MissingDependency { dep: missing.clone() },
                );
            } else {
                let chain = trace_cycle_chain(name, deps, &active_set);
                self.blocked.insert(name.clone(), SelectionVerdict::Cycle { chain });
            }
        }
    }
}

fn trace_cycle_chain(start: &str, deps: &BTreeMap<String, Vec<String>>, active_set: &BTreeSet<&str>) -> Vec<String> {
    let mut path = vec![start.to_owned()];
    let mut curr = start;
    while let Some(next) = deps.get(curr).and_then(|reqs| {
        reqs.iter()
            .find(|d| deps.contains_key(*d) && !active_set.contains(d.as_str()))
    }) {
        if let Some(pos) = path.iter().position(|n| n == next) {
            let mut chain = path[pos..].to_vec();
            chain.push(next.clone());
            return chain;
        }
        path.push(next.clone());
        curr = next;
    }
    path
}
