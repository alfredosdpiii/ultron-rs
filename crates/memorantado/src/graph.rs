//! memorantado's memory relations, read for the knowledge graph's Neo4j mirror (crates/graph): every memory of the
//! project (active, superseded and invalidated), which memory superseded which (`supersedesId`), and the open
//! conflicts between them. Only read: nothing here writes to memorantado.

use crate::backend::{MemorantadoBackend, MemorantadoOptions};
use crate::json_ext::JsonExt;
use crate::resolve::Endpoint;
use blocking_http::Transport;
use kernel::Signal;
use kernel_apis::MemoryError;
use std::sync::Arc;
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

/// A list request's deadline and the largest answer read.
pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// Memories asked for per page, and at most in all.
pub const PAGE: usize = 500;
pub const MAX_MEMORIES: usize = 20_000;
/// Characters of a memory's content kept.
pub const CONTENT_CHARS: usize = 300;

#[derive(Clone, Debug, PartialEq)]
pub struct MemoryNode {
    pub id: i64,
    pub key: Option<String>,
    pub kind: String,
    pub subject: String,
    /// `active`, `superseded` or `invalidated`.
    pub status: String,
    pub content: String,
    pub tags: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MemoryGraph {
    pub memories: Vec<MemoryNode>,
    /// (newer, older): the newer memory replaced the older one.
    pub supersedes: Vec<(i64, i64)>,
    /// (memory, conflicting memory, reason), open conflicts only.
    pub conflicts: Vec<(i64, i64, String)>,
}

impl Endpoint {
    /// A client for [`MemorantadoBackend::project_graph`] (no scope: it lists the whole project), over `transport`
    /// (`None`: a real one).
    pub fn graph_backend(
        &self,
        transport: Option<Arc<dyn Transport>>,
    ) -> Result<MemorantadoBackend, MemoryError> {
        MemorantadoBackend::new(MemorantadoOptions {
            timeout: TIMEOUT,
            max_response_bytes: MAX_BYTES,
            transport,
            ..MemorantadoOptions::new(&self.url, &self.project, JsonMap::new())
        })
    }
}

fn parse_memory_item(item: &JsonValue, default_status: &str) -> Option<(MemoryNode, Option<i64>)> {
    let id = item.at("id").as_i64()?;
    let text = |key: &str| item.at(key).as_str().unwrap_or_default().to_string();
    let node = MemoryNode {
        id,
        key: item.at("key").as_str().map(str::to_string),
        kind: text("kind"),
        subject: text("subject"),
        status: item.at("status").as_str().unwrap_or(default_status).to_string(),
        content: text("content").chars().take(CONTENT_CHARS).collect(),
        tags: item
            .at("tags")
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(JsonValue::as_str)
            .map(str::to_string)
            .collect(),
    };
    Some((node, item.at("supersedesId").as_i64()))
}

fn push_page_items(items: &[JsonValue], status: &str, graph: &mut MemoryGraph) -> bool {
    for item in items {
        let Some((node, older)) = parse_memory_item(item, status) else {
            continue;
        };
        if let Some(older) = older {
            graph.supersedes.push((node.id, older));
        }
        graph.memories.push(node);
        if graph.memories.len() == MAX_MEMORIES {
            return true;
        }
    }
    false
}

impl MemorantadoBackend {
    fn collect_status_memories(
        &self,
        status: &str,
        graph: &mut MemoryGraph,
        signal: &Signal,
    ) -> Result<bool, String> {
        let mut offset = 0;
        loop {
            let query = [
                ("status", status.to_string()),
                ("limit", PAGE.to_string()),
                ("offset", offset.to_string()),
            ];
            let page = self
                .call("GET", "/semantic-memories", &query, None, false, signal)?
                .unwrap_or(JsonValue::Null);
            let items = page
                .as_array()
                .ok_or("memorantado's memory list is not a list")?;
            if push_page_items(items, status, graph) {
                return Ok(true);
            }
            if items.len() < PAGE {
                return Ok(false);
            }
            offset += PAGE;
        }
    }

    fn collect_conflicts(&self, graph: &mut MemoryGraph, signal: &Signal) -> Result<(), String> {
        let conflicts = self
            .call("GET", "/memory-conflicts", &[], None, false, signal)?
            .unwrap_or(JsonValue::Null);
        for conflict in conflicts.as_array().into_iter().flatten() {
            if let (Some(first_id), Some(second_id)) = (
                conflict.at("memoryId").as_i64(),
                conflict.at("conflictingId").as_i64(),
            ) {
                let reason = conflict.at("reason").as_str().unwrap_or_default().to_string();
                graph.conflicts.push((first_id, second_id, reason));
            }
        }
        Ok(())
    }

    /// The project's memories (at most [`MAX_MEMORIES`], their content cut at [`CONTENT_CHARS`]) and the links
    /// between them, page by page.
    pub fn project_graph(&self, signal: &Signal) -> Result<MemoryGraph, String> {
        let mut graph = MemoryGraph::default();
        for status in ["active", "superseded", "invalidated"] {
            if self.collect_status_memories(status, &mut graph, signal)? {
                break;
            }
        }
        self.collect_conflicts(&mut graph, signal)?;
        Ok(graph)
    }
}
