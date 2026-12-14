use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::ael::{self, AEL_SPEC_REL_PATH};
use crate::ael_cli;
use crate::discover::path_matches_glob;
use crate::model::Provenance;
use crate::review::git::{blob_sha_at_rev, git_stdout, path_exists_in_rev};
use crate::review::types::{
    AelContractRole, AelLink, AelRevisionStatus, AelVerifier, MatchedAelContract, ReviewAelContext, ReviewFileSummary,
    ReviewSymbolChange,
};

const MAX_CONTRACTS: usize = 24;
const CONTRACT_KINDS: &[&str] = &[
    "invariant",
    "constraint",
    "requirement",
    "interface",
    "decision",
    "flow",
    "assumption",
    "tradeoff",
];

#[derive(Deserialize)]
struct InspectDoc {
    #[serde(default)]
    matches: Vec<InspectMatch>,
    #[serde(default)]
    compile_errors: Vec<String>,
}

#[derive(Deserialize)]
struct InspectMatch {
    entity: InspectEntity,
    impl_binding: Option<InspectBinding>,
    #[serde(default)]
    outgoing: Vec<InspectEdge>,
    #[serde(default)]
    incoming: Vec<InspectEdge>,
}

#[derive(Deserialize)]
struct InspectEntity {
    key: EntityKey,
    #[serde(default)]
    title: String,
    #[serde(default)]
    statement: String,
    loc: Option<InspectLoc>,
}

#[derive(Clone, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct EntityKey {
    kind: String,
    id: String,
}

#[derive(Deserialize)]
struct InspectLoc {
    file: String,
    line: Option<usize>,
}

#[derive(Default, Deserialize)]
struct InspectBinding {
    #[serde(default)]
    owns: Vec<Value>,
    #[serde(default)]
    code: Vec<InspectRef>,
    #[serde(default)]
    verified_by: Vec<InspectRef>,
}

#[derive(Deserialize)]
struct InspectRef {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    file: String,
}

#[derive(Deserialize)]
struct InspectEdge {
    src: EntityKey,
    rel: String,
    dst: EntityKey,
}

struct Node {
    key: EntityKey,
    title: String,
    statement: String,
    source: Option<String>,
    owns: Vec<String>,
    code: Vec<(String, String)>,
    verified_by: Vec<AelVerifier>,
}

#[derive(Default)]
struct ContractGraph {
    nodes: BTreeMap<EntityKey, Node>,
    edges: BTreeSet<(EntityKey, String, EntityKey)>,
}

fn owns_pattern(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        other => other.get("pattern").and_then(Value::as_str).map(str::to_string),
    }
}

fn builtin_key(kind: &str, id: &str) -> EntityKey {
    EntityKey {
        kind: kind.to_string(),
        id: id.to_string(),
    }
}

fn builtin_edges(key: &EntityKey, entity: &ael::AelEntity) -> Vec<(EntityKey, String, EntityKey)> {
    let links = [
        ("scope", &entity.scope),
        ("governs", &entity.governs),
        ("assumes", &entity.assumes),
        ("implements", &entity.implements),
    ];
    links
        .into_iter()
        .flat_map(|(rel, refs)| {
            refs.iter()
                .map(move |target| (key.clone(), rel.to_string(), builtin_key(&target.kind, &target.id)))
        })
        .collect()
}

impl ContractGraph {
    fn from_inspect_json(json: &str) -> Result<Self, String> {
        let doc: InspectDoc = serde_json::from_str(json).map_err(|e| format!("parse ael inspect JSON: {e}"))?;
        if let Some(first) = doc.compile_errors.first() {
            return Err(format!("ael spec does not compile: {first}"));
        }
        let mut graph = Self::default();
        for item in doc.matches {
            for edge in item.outgoing.into_iter().chain(item.incoming) {
                graph.edges.insert((edge.src, edge.rel, edge.dst));
            }
            let binding = item.impl_binding.unwrap_or_default();
            let node = Node {
                key: item.entity.key.clone(),
                title: item.entity.title,
                statement: item.entity.statement,
                source: item.entity.loc.map(|l| match l.line {
                    Some(line) => format!("{}:{line}", l.file),
                    None => l.file,
                }),
                owns: binding.owns.iter().filter_map(owns_pattern).collect(),
                code: binding.code.into_iter().map(|c| (c.name, c.file)).collect(),
                verified_by: binding
                    .verified_by
                    .into_iter()
                    .map(|v| AelVerifier {
                        kind: v.kind,
                        name: v.name,
                        file: v.file,
                    })
                    .collect(),
            };
            graph.nodes.insert(item.entity.key, node);
        }
        Ok(graph)
    }

    fn from_builtin_spec(spec: &ael::AelSpec) -> Self {
        let mut graph = Self::default();
        for entity in &spec.entities {
            let key = builtin_key(entity.kind.ref_kind(), &entity.id);
            graph.edges.extend(builtin_edges(&key, entity));
            graph.nodes.insert(
                key.clone(),
                Node {
                    key,
                    title: entity.title.clone(),
                    statement: entity.statement.clone(),
                    source: spec.source_path.clone(),
                    owns: Vec::new(),
                    code: Vec::new(),
                    verified_by: Vec::new(),
                },
            );
        }
        for bind in &spec.bindings {
            let key = builtin_key(&bind.target.kind, &bind.target.id);
            let Some(node) = graph.nodes.get_mut(&key) else {
                continue;
            };
            node.owns.extend(bind.owns.iter().map(|g| g.pattern.clone()));
            node.code
                .extend(bind.code.iter().map(|c| (c.symbol.clone(), c.file.clone())));
            node.verified_by.extend(bind.verified_by.iter().map(|name| AelVerifier {
                kind: "reference".to_string(),
                name: name.clone(),
                file: String::new(),
            }));
        }
        graph
    }

    fn bound_evidence(
        node: &Node,
        story_files: &[ReviewFileSummary],
        changed_symbols: &[ReviewSymbolChange],
    ) -> Vec<String> {
        let mut evidence = Vec::new();
        for (symbol, file) in &node.code {
            if !story_files.iter().any(|f| f.path == *file) {
                continue;
            }
            let changed = changed_symbols.iter().any(|c| c.file == *file && c.name == *symbol);
            let suffix = if changed { " (changed in story)" } else { "" };
            evidence.push(format!("Code binding `{symbol}` in `{file}`{suffix}"));
        }
        for glob in &node.owns {
            if let Some(file) = story_files.iter().find(|f| path_matches_glob(&f.path, glob)) {
                evidence.push(format!("Ownership glob `{glob}` matches `{}`", file.path));
            }
        }
        evidence
    }

    fn bound_nodes(
        &self,
        story_files: &[ReviewFileSummary],
        changed_symbols: &[ReviewSymbolChange],
    ) -> BTreeMap<&EntityKey, Vec<String>> {
        self.nodes
            .values()
            .filter_map(|n| {
                let evidence = Self::bound_evidence(n, story_files, changed_symbols);
                (!evidence.is_empty()).then_some((&n.key, evidence))
            })
            .collect()
    }

    fn links_to_bound<'a>(
        &'a self,
        bound: &BTreeMap<&EntityKey, Vec<String>>,
    ) -> BTreeMap<&'a EntityKey, Vec<AelLink>> {
        let mut linked: BTreeMap<&EntityKey, Vec<AelLink>> = BTreeMap::new();
        for (src, rel, dst) in &self.edges {
            for (anchor, other, outgoing) in [(src, dst, true), (dst, src, false)] {
                if !bound.contains_key(anchor) || !self.nodes.contains_key(other) {
                    continue;
                }
                let link = AelLink {
                    rel: rel.clone(),
                    kind: anchor.kind.clone(),
                    id: anchor.id.clone(),
                    outgoing,
                };
                linked.entry(other).or_default().push(link);
            }
        }
        linked
    }

    fn matched_contracts(
        &self,
        story_files: &[ReviewFileSummary],
        changed_symbols: &[ReviewSymbolChange],
    ) -> Vec<MatchedAelContract> {
        let bound = self.bound_nodes(story_files, changed_symbols);
        let linked = self.links_to_bound(&bound);
        let mut contracts: Vec<MatchedAelContract> = bound
            .iter()
            .map(|(key, evidence)| self.contract(key, AelContractRole::Bound, evidence.clone(), Vec::new()))
            .collect();
        contracts.extend(
            linked
                .into_iter()
                .filter(|(key, _)| !bound.contains_key(key))
                .map(|(key, links)| self.contract(key, AelContractRole::Linked, Vec::new(), links)),
        );
        contracts.sort_by_key(|c| {
            (
                c.role,
                !CONTRACT_KINDS.contains(&c.kind.as_str()),
                c.kind.clone(),
                c.entity_id.clone(),
            )
        });
        contracts.truncate(MAX_CONTRACTS);
        contracts
    }

    fn contract(
        &self,
        key: &EntityKey,
        role: AelContractRole,
        binding_evidence: Vec<String>,
        links: Vec<AelLink>,
    ) -> MatchedAelContract {
        let node = &self.nodes[key];
        MatchedAelContract {
            kind: key.kind.clone(),
            entity_id: key.id.clone(),
            title: if node.title.is_empty() {
                key.id.clone()
            } else {
                node.title.clone()
            },
            statement: node.statement.clone(),
            role,
            binding_evidence,
            links,
            verified_by: node.verified_by.clone(),
            source: node.source.clone(),
            provenance: Provenance::Declared,
        }
    }
}

fn discover_spec_paths(repo_root: &Path) -> Vec<String> {
    let mut paths: Vec<String> = std::fs::read_dir(repo_root.join(".ael"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.ends_with(".k").then(|| format!(".ael/{name}"))
        })
        .collect();
    if repo_root.join(AEL_SPEC_REL_PATH).is_file() {
        paths.push(AEL_SPEC_REL_PATH.to_string());
    }
    paths.sort();
    paths
}

fn working_blob_sha(repo_root: &Path, rel_path: &str) -> Option<String> {
    git_stdout(repo_root, &["hash-object", "--", rel_path])
}

/// Compares the working-copy spec files with the reviewed revisions so a modified or untracked spec is never shown as committed.
fn classify_revision(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    spec_paths: &[String],
) -> (AelRevisionStatus, String) {
    let head_rev = if head_sha == "WORKING_TREE" { "HEAD" } else { head_sha };
    let committed: Vec<&String> = spec_paths
        .iter()
        .filter(|p| blob_sha_at_rev(repo_root, head_rev, p).is_some())
        .collect();
    if committed.is_empty() {
        return (
            AelRevisionStatus::LocalOnly,
            "AEL spec exists only in the working copy (untracked or uncommitted); it is not pinned to the reviewed revision."
                .to_string(),
        );
    }
    let all_match = committed.len() == spec_paths.len()
        && committed
            .iter()
            .all(|p| blob_sha_at_rev(repo_root, head_rev, p) == working_blob_sha(repo_root, p));
    if !all_match {
        return (
            AelRevisionStatus::WorkingCopyModified,
            "AEL contracts are read from the working copy, which differs from the spec committed at the reviewed head."
                .to_string(),
        );
    }
    if spec_paths.iter().any(|p| path_exists_in_rev(repo_root, base_sha, p)) {
        (
            AelRevisionStatus::InBaseAndHead,
            "AEL spec in the working copy matches the committed head and exists in the base.".to_string(),
        )
    } else {
        (
            AelRevisionStatus::InHead,
            "AEL spec in the working copy matches the committed head (new since base).".to_string(),
        )
    }
}

fn load_graph(repo_root: &Path, spec_paths: &[String]) -> Result<ContractGraph, String> {
    if spec_paths.iter().any(|p| p.starts_with(".ael/")) {
        return match ael_cli::inspect_all_json(repo_root) {
            Ok(json) => ContractGraph::from_inspect_json(&json),
            Err(err) => Err(err.0),
        };
    }
    std::fs::read_to_string(repo_root.join(AEL_SPEC_REL_PATH))
        .map_err(|e| e.to_string())
        .and_then(|raw| ael::parse_ael(&raw).map_err(|e| e.0))
        .map(|spec| ContractGraph::from_builtin_spec(&spec))
}

/// Resolves the AEL contracts a story touches, labelling that they are read from the working copy.
pub fn resolve_story_ael(
    repo_root: &Path,
    base_sha: &str,
    head_sha: &str,
    story_files: &[ReviewFileSummary],
    changed_symbols: &[ReviewSymbolChange],
) -> ReviewAelContext {
    let spec_paths = discover_spec_paths(repo_root);
    if spec_paths.is_empty() {
        return ReviewAelContext {
            revision_status: AelRevisionStatus::Absent,
            status_note: "No `.ael/` or `.ultron/spec.ael` specification found in this repository.".to_string(),
            spec_paths,
            matched_contracts: Vec::new(),
        };
    }
    let (revision_status, status_note) = classify_revision(repo_root, base_sha, head_sha, &spec_paths);
    let graph = load_graph(repo_root, &spec_paths);
    let unavailable = graph.as_ref().err().map(|reason| {
        (
            AelRevisionStatus::Unavailable,
            format!("AEL contracts could not be read from the working copy: {reason}"),
        )
    });
    let (revision_status, status_note) = unavailable.unwrap_or((revision_status, status_note));
    let matched_contracts = graph.map_or_else(|_| Vec::new(), |g| g.matched_contracts(story_files, changed_symbols));
    ReviewAelContext {
        revision_status,
        status_note,
        spec_paths,
        matched_contracts,
    }
}
