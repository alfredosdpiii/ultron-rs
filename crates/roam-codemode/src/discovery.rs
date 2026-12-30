//! Namespace catalog, discovery, and TypeScript declaration rendering matching upstream `discovery.ts`.

use crate::names::{comparable_name, to_codemode_identifier};
use crate::ranking::{SearchDocument, rank_documents};
use crate::types::CodemodeToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const KEY_DESC: &str = "description";
const KEY_PROPS: &str = "properties";
const KEY_REQ: &str = "required";
const KEY_ENUM: &str = "enum";
const KEY_TYPE: &str = "type";
const KEY_ITEMS: &str = "items";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceEntry {
    pub namespace: String,
    pub description: String,
    pub tools: Vec<CodemodeToolSpec>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceCatalog {
    pub namespaces: BTreeMap<String, NamespaceEntry>,
}

impl NamespaceCatalog {
    pub fn from_tools(tools: &[CodemodeToolSpec], descriptions: &BTreeMap<String, String>) -> Self {
        let mut namespaces: BTreeMap<String, NamespaceEntry> = BTreeMap::new();
        for tool in tools {
            let entry = namespaces
                .entry(tool.namespace.clone())
                .or_insert_with(|| NamespaceEntry {
                    namespace: tool.namespace.clone(),
                    description: descriptions.get(&tool.namespace).cloned().unwrap_or_default(),
                    tools: Vec::new(),
                });
            entry.tools.push(tool.clone());
        }
        Self { namespaces }
    }

    pub fn namespace_names(&self) -> Vec<String> {
        self.namespaces.keys().cloned().collect()
    }

    pub fn resolve_namespace(&self, query: &str) -> Option<&NamespaceEntry> {
        if let Some(exact) = self.namespaces.get(query) {
            return Some(exact);
        }
        let wanted = comparable_name(query);
        let mut matched: Option<&NamespaceEntry> = None;
        for entry in self.namespaces.values() {
            if comparable_name(&entry.namespace) == wanted {
                if matched.is_some() {
                    return None;
                }
                matched = Some(entry);
            }
        }
        matched
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchCatalogResult {
    pub query: String,
    pub namespace: Option<String>,
    pub matches: Vec<CodemodeToolSpec>,
    pub declarations: String,
}

fn schema_text(schema: Option<&Value>) -> String {
    let Some(Value::Object(map)) = schema else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(desc) = map.get(KEY_DESC).and_then(Value::as_str) {
        parts.push(desc.to_owned());
    }
    if let Some(Value::Object(props)) = map.get(KEY_PROPS) {
        for (prop_name, prop_val) in props {
            parts.push(prop_name.clone());
            if let Some(desc) = prop_val.get(KEY_DESC).and_then(Value::as_str) {
                parts.push(desc.to_owned());
            }
        }
    }
    parts.join(" ")
}

/// Searches the catalog (or a single namespace) using Okapi BM25 ranking.
pub fn search_catalog(
    catalog: &NamespaceCatalog,
    query: &str,
    namespace: Option<&str>,
    limit: usize,
) -> SearchCatalogResult {
    let mut pool: Vec<(&NamespaceEntry, &CodemodeToolSpec)> = Vec::new();
    if let Some(ns) = namespace {
        if let Some(entry) = catalog.resolve_namespace(ns) {
            pool.extend(entry.tools.iter().map(|t| (entry, t)));
        }
    } else {
        for entry in catalog.namespaces.values() {
            pool.extend(entry.tools.iter().map(|t| (entry, t)));
        }
    }

    let docs: Vec<SearchDocument> = pool
        .iter()
        .map(|(entry, tool)| SearchDocument {
            name: tool.name.clone(),
            text: format!("{} {}", tool.description, schema_text(tool.input_schema.as_ref())),
            namespace_text: if namespace.is_some() {
                None
            } else {
                Some(format!("{} {}", entry.namespace, entry.description))
            },
        })
        .collect();

    let by_name: BTreeMap<&str, &CodemodeToolSpec> = pool.iter().map(|(_, t)| (t.name.as_str(), *t)).collect();
    let matches: Vec<CodemodeToolSpec> = rank_documents(query, &docs, limit)
        .iter()
        .filter_map(|name| by_name.get(name.as_str()).map(|t| (*t).clone()))
        .collect();
    let declarations = render_declarations(&matches);

    SearchCatalogResult {
        query: query.to_owned(),
        namespace: namespace.map(str::to_owned),
        matches,
        declarations,
    }
}

/// Renders a TypeScript-style namespace description matching `api("<namespace>")`.
pub fn describe_namespace(catalog: &NamespaceCatalog, namespace: &str) -> Option<String> {
    let entry = catalog.resolve_namespace(namespace)?;
    let mut out = format!("// namespace: {}\n", entry.namespace);
    if !entry.description.is_empty() {
        out.push_str(&format!("// {}\n", entry.description));
    }
    out.push_str(&render_declarations(&entry.tools));
    Some(out)
}

fn render_object_schema(obj: &serde_json::Map<String, Value>, depth: usize) -> String {
    let Some(Value::Object(props)) = obj.get(KEY_PROPS) else {
        return if obj.get(KEY_TYPE).and_then(Value::as_str) == Some("object") {
            "Record<string, unknown>".to_owned()
        } else {
            "unknown".to_owned()
        };
    };
    let required: BTreeSet<&str> = obj
        .get(KEY_REQ)
        .and_then(Value::as_array)
        .map_or_default(|arr| arr.iter().filter_map(Value::as_str).collect());
    let members: Vec<String> = props
        .iter()
        .map(|(k, v)| {
            let opt = if required.contains(k.as_str()) { "" } else { "?" };
            format!("{k}{opt}: {}", render_schema_type(Some(v), depth + 1))
        })
        .collect();
    format!("{{ {} }}", members.join("; "))
}

fn render_schema_type(schema: Option<&Value>, depth: usize) -> String {
    if depth >= 4 {
        return "{…}".to_owned();
    }
    let Some(Value::Object(obj)) = schema else {
        return "unknown".to_owned();
    };
    if let Some(Value::Array(variants)) = obj.get(KEY_ENUM) {
        let parts: Vec<String> = variants.iter().filter_map(|v| serde_json::to_string(v).ok()).collect();
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    match obj.get(KEY_TYPE).and_then(Value::as_str) {
        Some("string") => "string".to_owned(),
        Some("number" | "integer") => "number".to_owned(),
        Some("boolean") => "boolean".to_owned(),
        Some("null") => "null".to_owned(),
        Some("array") => format!("{}[]", render_schema_type(obj.get(KEY_ITEMS), depth + 1)),
        Some("object") | None => render_object_schema(obj, depth),
        _ => "unknown".to_owned(),
    }
}

pub fn render_declarations(tools: &[CodemodeToolSpec]) -> String {
    let mut lines = Vec::with_capacity(tools.len());
    for tool in tools {
        let id = to_codemode_identifier(&tool.name);
        let arg_ty = render_schema_type(tool.input_schema.as_ref(), 0);
        let ret_ty = render_schema_type(tool.output_schema.as_ref(), 0);
        if !tool.description.is_empty() {
            lines.push(format!("/** {} */", tool.description.replace("*/", "* /")));
        }
        lines.push(format!("declare function {id}(args: {arg_ty}): Promise<{ret_ty}>;"));
    }
    lines.join("\n")
}
