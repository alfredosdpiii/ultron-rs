//! Repository import graph cache (`.loki/graph.json`) for change-impact analysis.

use std::collections::BTreeMap;
use std::path::Path;
use ultron_json::JsonValue;

pub const NODE_DIM: usize = 16;

#[derive(Debug, Clone, Default)]
pub struct CachedNode {
    pub features: [f32; NODE_DIM],
    pub out_edges: Vec<String>,
    pub in_edges: Vec<String>,
    pub exports: Vec<String>,
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RepoGraph {
    pub nodes: BTreeMap<String, CachedNode>,
    pub repo_mean: [f32; NODE_DIM],
}

fn string_list(val: &JsonValue, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

fn feature_array(val: &JsonValue) -> [f32; NODE_DIM] {
    let mut out = [0.0f32; NODE_DIM];
    if let Some(arr) = val.as_array() {
        for (slot, item) in out.iter_mut().zip(arr.iter()) {
            *slot = item.as_f64().unwrap_or(0.0) as f32;
        }
    }
    out
}

fn parse_cached_node(entry: &JsonValue) -> CachedNode {
    let features = entry
        .get("features")
        .map(feature_array)
        .unwrap_or([0.0; NODE_DIM]);
    CachedNode {
        features,
        out_edges: string_list(entry, "out_edges"),
        in_edges: string_list(entry, "in_edges"),
        exports: string_list(entry, "exports"),
        refs: string_list(entry, "refs"),
    }
}

impl RepoGraph {
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let parsed = ultron_json::parse(raw).ok()?;
        let JsonValue::Object(root_obj) = parsed else {
            return None;
        };

        let repo_mean = root_obj
            .get("repo_mean")
            .map(feature_array)
            .unwrap_or([0.0; NODE_DIM]);

        let mut nodes = BTreeMap::new();
        if let Some(JsonValue::Object(node_map)) = root_obj.get("nodes") {
            for (path, entry) in node_map.iter() {
                nodes.insert(path.clone(), parse_cached_node(entry));
            }
        }

        Some(Self { nodes, repo_mean })
    }

    pub fn build(root: &Path) -> Self {
        let mut nodes = BTreeMap::new();
        let tracked = crate::compat::git_output(root, &["ls-files"])
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        for rel in tracked.into_iter().take(500) {
            if crate::rules::language(&rel).is_some() {
                nodes.insert(rel, CachedNode::default());
            }
        }

        Self {
            nodes,
            repo_mean: [0.0; NODE_DIM],
        }
    }
}
