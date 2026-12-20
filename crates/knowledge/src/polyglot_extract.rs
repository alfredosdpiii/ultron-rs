//! Lightweight extraction for Elixir (`.ex`/`.exs`) and Go (`.go`) backend codebases.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use ultron_regex::Regex;

use crate::extract::{Call, Construct, Extracted, Import, MAX_IMPORTS, Symbol};

static EX_MOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*defmodule\s+([A-Za-z0-9_.]+)\s+do").expect("valid ex mod regex")
});
static EX_DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*defp?\s+([a-z_][a-zA-Z0-9_?!]*)\s*(?:\(|,)").expect("valid ex def regex")
});
static EX_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:alias|import|use)\s+([A-Za-z0-9_.]+)").expect("valid ex import regex")
});
static EX_ROUTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    let pat = concat!(
        r#"^\s*(get|post|put|patch|delete)\s+"([^"]+)"\s*,"#,
        r#"\s*([A-Za-z0-9_.]+)\s*,\s*:([a-zA-Z0-9_]+)"#,
    );
    Regex::new(pat).expect("valid ex route regex")
});

static GO_FUNC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*func\s+(?:\([^)]*\)\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*\(")
        .expect("valid go func regex")
});
static GO_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+(?:struct|interface)")
        .expect("valid go type")
});
static GO_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*(?:import\s+)?"([^"]+)""#).expect("valid go import regex")
});

/// Extracts Elixir modules, functions, imports, and Phoenix routes.
pub(crate) fn extract_elixir(text: &str) -> Extracted {
    let mut kinds: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    let mut symbols = Vec::new();
    let mut imports = Vec::new();
    let mut calls = Vec::new();
    let mut current_module: Option<String> = None;

    for (idx, line) in text.lines().enumerate() {
        let line_no = (idx as i64) + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(caps) = EX_MOD_RE.captures(trimmed)
            && let Some(m) = caps.get(1)
        {
            let name = m.as_str().to_string();
            current_module = Some(name.clone());
            symbols.push(Symbol {
                name,
                kind: "module".to_string(),
                line: line_no,
                end_line: line_no,
                parent: None,
            });
            continue;
        }
        if let Some(caps) = EX_DEF_RE.captures(trimmed)
            && let Some(fn_name) = caps.get(1)
        {
            symbols.push(Symbol {
                name: fn_name.as_str().to_string(),
                kind: "function".to_string(),
                line: line_no,
                end_line: line_no + 8,
                parent: current_module.clone(),
            });
            continue;
        }
        if let Some(caps) = EX_IMPORT_RE.captures(trimmed)
            && let Some(mod_name) = caps.get(1)
            && imports.len() < MAX_IMPORTS
        {
            imports.push(Import {
                module: mod_name.as_str().to_string(),
                name: None,
                line: line_no,
            });
            continue;
        }
        if let Some(caps) = EX_ROUTE_RE.captures(trimmed)
            && let (Some(method), Some(path), Some(controller), Some(action)) =
                (caps.get(1), caps.get(2), caps.get(3), caps.get(4))
        {
            let key = format!("ex:route:{}:{}", method.as_str(), path.as_str());
            let entry = kinds.entry(key).or_insert((line_no, 0));
            entry.1 += 1;
            calls.push(Call {
                caller: current_module.clone(),
                callee: action.as_str().to_string(),
                receiver: Some(controller.as_str().to_string()),
                line: line_no,
            });
        }
    }

    let constructs = kinds
        .into_iter()
        .map(|(kind, (line, count))| Construct { kind, line, count })
        .collect();

    Extracted {
        constructs,
        symbols,
        calls,
        imports,
    }
}

/// Extracts Go functions, types, and imports.
pub(crate) fn extract_go(text: &str) -> Extracted {
    let mut symbols = Vec::new();
    let mut imports = Vec::new();

    for (idx, line) in text.lines().enumerate() {
        let line_no = (idx as i64) + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if let Some(caps) = GO_FUNC_RE.captures(trimmed)
            && let Some(name) = caps.get(1)
        {
            symbols.push(Symbol {
                name: name.as_str().to_string(),
                kind: "function".to_string(),
                line: line_no,
                end_line: line_no + 10,
                parent: None,
            });
        } else if let Some(caps) = GO_TYPE_RE.captures(trimmed)
            && let Some(name) = caps.get(1)
        {
            symbols.push(Symbol {
                name: name.as_str().to_string(),
                kind: "struct".to_string(),
                line: line_no,
                end_line: line_no + 6,
                parent: None,
            });
        } else if let Some(caps) = GO_IMPORT_RE.captures(trimmed)
            && let Some(pkg) = caps.get(1)
            && imports.len() < MAX_IMPORTS
        {
            imports.push(Import {
                module: pkg.as_str().to_string(),
                name: None,
                line: line_no,
            });
        }
    }

    Extracted {
        constructs: Vec::new(),
        symbols,
        calls: Vec::new(),
        imports,
    }
}
