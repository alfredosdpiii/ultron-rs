//! `mcp.json` parsing, deterministic source precedence, server/tool naming, and schema hashing.

use super::types::{
    DEFAULT_CALL_TIMEOUT_MS, MAX_NAME_PART_LEN, McpError, McpNamedTool, McpOrigin, McpResolvedServer, McpServerConfig,
    McpSourceKind, McpToolSpec, McpTransportConfig,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpFile {
    #[serde(default)]
    mcp_servers: BTreeMap<String, RawMcpServerEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMcpServerEntry {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    env_allowlist: Vec<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    credential_id: Option<String>,
    #[serde(default)]
    sse: Option<bool>,
    #[serde(default)]
    disabled: bool,
    #[serde(default)]
    disabled_tools: BTreeSet<String>,
    #[serde(default)]
    call_timeout_ms: Option<u64>,
}

fn build_transport_config(id: &str, entry: &RawMcpServerEntry) -> Result<McpTransportConfig, McpError> {
    match (&entry.command, &entry.url) {
        (Some(command), None) => {
            if command.trim().is_empty() {
                return Err(McpError::InvalidConfig(format!(
                    "mcp server `{id}` stdio command must not be empty"
                )));
            }
            Ok(McpTransportConfig::Stdio {
                command: command.clone(),
                args: entry.args.clone(),
                cwd: entry.cwd.clone(),
                env_allowlist: entry.env_allowlist.clone(),
                extra_env: entry.env.clone(),
            })
        }
        (None, Some(url)) => {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(McpError::InvalidConfig(format!(
                    "mcp server `{id}` url must start with http:// or https://"
                )));
            }
            Ok(McpTransportConfig::Http {
                url: url.clone(),
                headers: entry.headers.clone(),
                credential_id: entry.credential_id.clone(),
                sse_enabled: entry.sse.unwrap_or(true),
            })
        }
        (Some(_), Some(_)) => Err(McpError::InvalidConfig(format!(
            "mcp server `{id}` cannot set both command and url"
        ))),
        (None, None) => Err(McpError::InvalidConfig(format!(
            "mcp server `{id}` must set either command or url"
        ))),
    }
}

pub fn parse_mcp_json(
    text: &str,
    source_kind: McpSourceKind,
    source_path: Option<PathBuf>,
    machine_id: &str,
    trusted: bool,
    launch_consent: bool,
) -> Result<Vec<(McpServerConfig, McpOrigin)>, McpError> {
    let parsed: RawMcpFile =
        serde_json::from_str(text).map_err(|err| McpError::InvalidConfig(format!("invalid mcp.json: {err}")))?;
    let mut out = Vec::with_capacity(parsed.mcp_servers.len());
    for (alias, entry) in parsed.mcp_servers {
        let id = alias.trim().to_owned();
        if id.is_empty() {
            return Err(McpError::InvalidConfig("mcp server alias must not be empty".to_owned()));
        }
        let transport = build_transport_config(&id, &entry)?;
        let cfg = McpServerConfig {
            name: entry.name.unwrap_or_else(|| id.clone()),
            id,
            description: entry.description.unwrap_or_default(),
            instructions: entry.instructions.unwrap_or_default(),
            transport,
            enabled: !entry.disabled,
            disabled_tools: entry.disabled_tools,
            machine_id: machine_id.to_owned(),
            launch_consent,
            call_timeout_ms: entry.call_timeout_ms.unwrap_or(DEFAULT_CALL_TIMEOUT_MS),
        };
        let origin = McpOrigin {
            source_kind,
            source_path: source_path.clone(),
            machine_id: machine_id.to_owned(),
            trusted,
            launch_consent,
            shadowed_sources: Vec::new(),
        };
        out.push((cfg, origin));
    }
    Ok(out)
}

pub fn load_mcp_json_file(
    path: &Path,
    source_kind: McpSourceKind,
    machine_id: &str,
    trusted: bool,
    launch_consent: bool,
) -> Result<Vec<(McpServerConfig, McpOrigin)>, McpError> {
    if !path.is_file() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path).map_err(|err| McpError::Io(format!("read {}: {err}", path.display())))?;
    parse_mcp_json(
        &text,
        source_kind,
        Some(path.to_path_buf()),
        machine_id,
        trusted,
        launch_consent,
    )
}

pub fn name_part(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_underscore = false;
        } else if !out.is_empty() && !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.len() > MAX_NAME_PART_LEN {
        out.truncate(MAX_NAME_PART_LEN);
        while out.ends_with('_') {
            out.pop();
        }
    }
    if out.is_empty() { fallback.to_owned() } else { out }
}

pub fn hashed_part(plain: &str, seed: &str, taken: &mut BTreeSet<String>) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let hex = hex_encode(&digest);
    let mut len = 6;
    while len <= hex.len() {
        let candidate = format!("{plain}_{}", &hex[..len]);
        if !taken.contains(&candidate) {
            taken.insert(candidate.clone());
            return candidate;
        }
        len += 2;
    }
    let fallback = format!("{plain}_{hex}");
    taken.insert(fallback.clone());
    fallback
}

/// Resolves all configured sources with deterministic precedence:
/// `ConfiguredThing > ProjectFile > MachineGlobalFile`.
pub fn resolve_server_sources(candidates: Vec<(McpServerConfig, McpOrigin)>) -> Vec<McpResolvedServer> {
    let mut by_id: BTreeMap<String, (McpServerConfig, McpOrigin)> = BTreeMap::new();
    for (cfg, origin) in candidates {
        match by_id.get_mut(&cfg.id) {
            None => {
                by_id.insert(cfg.id.clone(), (cfg, origin));
            }
            Some((existing_cfg, existing_origin)) => {
                if origin.source_kind.precedence_rank() > existing_origin.source_kind.precedence_rank() {
                    let mut shadowed = existing_origin.shadowed_sources.clone();
                    shadowed.push(existing_origin.source_kind);
                    let mut new_origin = origin;
                    new_origin.shadowed_sources = shadowed;
                    *existing_cfg = cfg;
                    *existing_origin = new_origin;
                } else {
                    existing_origin.shadowed_sources.push(origin.source_kind);
                }
            }
        }
    }

    let mut plain_counts: BTreeMap<String, usize> = BTreeMap::new();
    for (cfg, _) in by_id.values() {
        let base = name_part(&cfg.name, "server");
        *plain_counts.entry(base).or_insert(0) += 1;
    }

    let mut taken = BTreeSet::new();
    let mut resolved = Vec::with_capacity(by_id.len());
    for (id, (cfg, origin)) in by_id {
        let plain = name_part(&cfg.name, "server");
        let part = if plain_counts.get(&plain).copied().unwrap_or(0) > 1 || taken.contains(&plain) {
            hashed_part(&plain, &format!("{id}:{}", origin.machine_id), &mut taken)
        } else {
            taken.insert(plain.clone());
            plain
        };
        let namespace = format!("mcp__{part}");
        resolved.push(McpResolvedServer {
            config: cfg,
            origin,
            namespace,
            namespace_part: part,
        });
    }
    resolved
}

pub fn disambiguate_server_tools(
    server: &McpResolvedServer,
    raw_tools: &[McpToolSpec],
    config_epoch: u64,
) -> Vec<McpNamedTool> {
    let mut active: Vec<&McpToolSpec> = raw_tools
        .iter()
        .filter(|tool| !server.config.disabled_tools.contains(&tool.name))
        .collect();
    active.sort_by(|a, b| a.name.cmp(&b.name));

    let mut plain_counts: BTreeMap<String, usize> = BTreeMap::new();
    for tool in &active {
        let plain = name_part(&tool.name, "tool");
        *plain_counts.entry(plain).or_insert(0) += 1;
    }

    let mut taken = BTreeSet::new();
    let mut out = Vec::with_capacity(active.len());
    for (idx, tool) in active.into_iter().enumerate() {
        let plain = name_part(&tool.name, "tool");
        let member_name = if plain_counts.get(&plain).copied().unwrap_or(0) > 1 || taken.contains(&plain) {
            hashed_part(&plain, &format!("{}:{}:{idx}", server.config.id, tool.name), &mut taken)
        } else {
            taken.insert(plain.clone());
            plain
        };
        let canonical_name = format!("{}__{}", server.namespace, member_name);
        let description = if !tool.description.trim().is_empty() {
            tool.description.trim().to_owned()
        } else if let Some(title) = tool.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            title.to_owned()
        } else {
            format!("The MCP tool {} of {}.", tool.name, server.config.name)
        };
        out.push(McpNamedTool {
            canonical_name,
            namespace: server.namespace.clone(),
            member_name,
            server_id: server.config.id.clone(),
            raw_tool_name: tool.name.clone(),
            description,
            input_schema: tool.input_schema.clone(),
            output_schema: tool.output_schema.clone(),
            origin: server.origin.clone(),
            config_epoch,
        });
    }
    out
}

pub fn compute_schema_hash(tools: &[McpToolSpec]) -> String {
    let mut sorted = tools.to_vec();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    let mut hasher = Sha256::new();
    for tool in &sorted {
        hasher.update(tool.name.as_bytes());
        hasher.update(b"\0");
        hasher.update(tool.description.as_bytes());
        hasher.update(b"\0");
        hasher.update(canonical_json(&tool.input_schema).as_bytes());
        hasher.update(b"\0");
        if let Some(output) = &tool.output_schema {
            hasher.update(canonical_json(output).as_bytes());
        }
        hasher.update(b"\n");
    }
    hex_encode(&hasher.finalize())
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(a, _)| *a);
            let mut s = String::from("{");
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                if let Ok(key_json) = serde_json::to_string(k) {
                    s.push_str(&key_json);
                }
                s.push(':');
                s.push_str(&canonical_json(v));
            }
            s.push('}');
            s
        }
        Value::Array(arr) => {
            let mut s = String::from("[");
            for (i, v) in arr.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&canonical_json(v));
            }
            s.push(']');
            s
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}
