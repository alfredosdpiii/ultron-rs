//! MCP server manager: discovery, source precedence, live credential/config revocation,
//! stdio process lifecycle, schema-change refresh, and bounded code-mode tool invocation.

use super::config::{compute_schema_hash, disambiguate_server_tools, load_mcp_json_file, resolve_server_sources};
use super::transport::{HttpRpcEndpoint, StdioMcpClient, StdioSpawnSpec, parse_tools_list_result};
use super::types::{
    DEFAULT_SHUTDOWN_WAIT_MS, McpCredentialRecord, McpError, McpNamedTool, McpOrigin, McpRefreshReport,
    McpResolvedServer, McpServerConfig, McpServerSummary, McpSourceKind, McpToolCallRequest, McpToolCallResult,
    McpToolSpec, McpTransportConfig,
};
use crate::vault::SecretVault;
use roam_core::id::ThingId;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, watch};

#[derive(Clone, Debug)]
struct FileSourceSpec {
    path: PathBuf,
    machine_id: String,
    trusted: bool,
    launch_consent: bool,
}

#[derive(Default)]
struct CachedCatalogEntry {
    raw_tools: Vec<McpToolSpec>,
    named_tools: Vec<McpNamedTool>,
    schema_hash: Option<String>,
}

struct ResolvedCallTarget {
    server: McpResolvedServer,
    raw_tool_name: String,
    bearer_token: Option<String>,
}

struct McpState {
    configured_things: BTreeMap<String, (McpServerConfig, bool)>,
    machine_global_file: Option<FileSourceSpec>,
    project_file: Option<FileSourceSpec>,
    resolved: BTreeMap<String, McpResolvedServer>,
    catalog: BTreeMap<String, CachedCatalogEntry>,
    credentials: BTreeMap<String, McpCredentialRecord>,
    tool_index: BTreeMap<String, (String, String)>,
}

impl McpState {
    fn new() -> Self {
        Self {
            configured_things: BTreeMap::new(),
            machine_global_file: None,
            project_file: None,
            resolved: BTreeMap::new(),
            catalog: BTreeMap::new(),
            credentials: BTreeMap::new(),
            tool_index: BTreeMap::new(),
        }
    }

    fn rebuild_tool_index(&mut self, epoch: u64) {
        self.tool_index.clear();
        for (server_id, server) in &self.resolved {
            if let Some(entry) = self.catalog.get_mut(server_id) {
                entry.named_tools = disambiguate_server_tools(server, &entry.raw_tools, epoch);
                for named in &entry.named_tools {
                    self.tool_index.insert(
                        named.canonical_name.clone(),
                        (server_id.clone(), named.raw_tool_name.clone()),
                    );
                }
            }
        }
    }

    fn collect_candidates(&self) -> Result<Vec<(McpServerConfig, McpOrigin)>, McpError> {
        let mut candidates = Vec::new();
        if let Some(spec) = &self.machine_global_file {
            candidates.extend(load_mcp_json_file(
                &spec.path,
                McpSourceKind::MachineGlobalFile,
                &spec.machine_id,
                spec.trusted,
                spec.launch_consent,
            )?);
        }
        if let Some(spec) = &self.project_file {
            candidates.extend(load_mcp_json_file(
                &spec.path,
                McpSourceKind::ProjectFile,
                &spec.machine_id,
                spec.trusted,
                spec.launch_consent,
            )?);
        }
        for (cfg, trusted) in self.configured_things.values() {
            let origin = McpOrigin {
                source_kind: McpSourceKind::ConfiguredThing,
                source_path: None,
                machine_id: cfg.machine_id.clone(),
                trusted: *trusted,
                launch_consent: cfg.launch_consent,
                shadowed_sources: Vec::new(),
            };
            candidates.push((cfg.clone(), origin));
        }
        Ok(candidates)
    }

    fn recompute_resolved(&mut self, epoch: u64) -> Result<Vec<String>, McpError> {
        let resolved_list = resolve_server_sources(self.collect_candidates()?);
        let mut next_resolved = BTreeMap::new();
        let mut changed_or_removed = Vec::new();

        for server in resolved_list {
            let id = server.config.id.clone();
            if let Some(prev) = self.resolved.get(&id)
                && (prev.config.transport != server.config.transport
                    || prev.config.enabled != server.config.enabled
                    || prev.origin.trusted != server.origin.trusted
                    || prev.origin.launch_consent != server.origin.launch_consent)
            {
                changed_or_removed.push(id.clone());
            }
            next_resolved.insert(id, server);
        }
        for old_id in self.resolved.keys() {
            if !next_resolved.contains_key(old_id) {
                changed_or_removed.push(old_id.clone());
                self.catalog.remove(old_id);
            }
        }
        self.resolved = next_resolved;
        self.rebuild_tool_index(epoch);
        Ok(changed_or_removed)
    }
}

struct LiveStdioHandle {
    client: Arc<Mutex<StdioMcpClient>>,
    cancel_tx: watch::Sender<bool>,
    pid: Option<u32>,
}

pub struct McpManager {
    vault: Arc<SecretVault>,
    state: RwLock<McpState>,
    live_stdio: Mutex<BTreeMap<String, LiveStdioHandle>>,
    server_cancels: RwLock<BTreeMap<String, watch::Sender<bool>>>,
    config_epoch: AtomicU64,
    shutdown_wait: Duration,
}

impl McpManager {
    pub fn new(vault: Arc<SecretVault>) -> Self {
        Self {
            vault,
            state: RwLock::new(McpState::new()),
            live_stdio: Mutex::new(BTreeMap::new()),
            server_cancels: RwLock::new(BTreeMap::new()),
            config_epoch: AtomicU64::new(1),
            shutdown_wait: Duration::from_millis(DEFAULT_SHUTDOWN_WAIT_MS),
        }
    }

    pub fn config_epoch(&self) -> u64 {
        self.config_epoch.load(Ordering::SeqCst)
    }

    fn bump_epoch(&self) -> u64 {
        self.config_epoch.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn cancel_channel_for(&self, server_id: &str) -> watch::Receiver<bool> {
        if let Ok(mut map) = self.server_cancels.write() {
            let entry = map
                .entry(server_id.to_owned())
                .or_insert_with(|| watch::channel(false).0);
            return entry.subscribe();
        }
        watch::channel(false).1
    }

    fn trigger_server_cancel(&self, server_id: &str) {
        if let Ok(mut map) = self.server_cancels.write()
            && let Some(tx) = map.remove(server_id)
        {
            tx.send_replace(true);
        }
    }

    async fn drop_stdio_handles(&self, server_ids: &[String]) {
        for id in server_ids {
            self.trigger_server_cancel(id);
            let removed = {
                let mut guard = self.live_stdio.lock().await;
                guard.remove(id)
            };
            if let Some(handle) = removed {
                handle.cancel_tx.send_replace(true);
                let mut client = handle.client.lock().await;
                client.shutdown_bounded(self.shutdown_wait).await;
            }
        }
    }

    pub async fn set_machine_global_file(
        &self,
        path: PathBuf,
        machine_id: impl Into<String>,
        launch_consent: bool,
    ) -> Result<u64, McpError> {
        let epoch = self.bump_epoch();
        let affected = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            guard.machine_global_file = Some(FileSourceSpec {
                path,
                machine_id: machine_id.into(),
                trusted: true,
                launch_consent,
            });
            guard.recompute_resolved(epoch)?
        };
        self.drop_stdio_handles(&affected).await;
        Ok(epoch)
    }

    pub async fn set_project_file(
        &self,
        path: PathBuf,
        machine_id: impl Into<String>,
        trusted: bool,
        launch_consent: bool,
    ) -> Result<u64, McpError> {
        let epoch = self.bump_epoch();
        let affected = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            guard.project_file = Some(FileSourceSpec {
                path,
                machine_id: machine_id.into(),
                trusted,
                launch_consent,
            });
            guard.recompute_resolved(epoch)?
        };
        self.drop_stdio_handles(&affected).await;
        Ok(epoch)
    }

    pub async fn reload_files(&self) -> Result<u64, McpError> {
        let epoch = self.bump_epoch();
        let affected = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            guard.recompute_resolved(epoch)?
        };
        self.drop_stdio_handles(&affected).await;
        Ok(epoch)
    }

    pub async fn upsert_configured_thing(&self, config: McpServerConfig, trusted: bool) -> Result<u64, McpError> {
        if config.id.trim().is_empty() {
            return Err(McpError::InvalidConfig("server id must not be empty".to_owned()));
        }
        let server_id = config.id.clone();
        let epoch = self.bump_epoch();
        let mut affected = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            guard.configured_things.insert(server_id.clone(), (config, trusted));
            guard.recompute_resolved(epoch)?
        };
        if !affected.contains(&server_id) {
            affected.push(server_id);
        }
        self.drop_stdio_handles(&affected).await;
        Ok(epoch)
    }

    pub async fn remove_configured_thing(&self, server_id: &str) -> Result<bool, McpError> {
        let epoch = self.bump_epoch();
        let (existed, mut affected) = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            let existed = guard.configured_things.remove(server_id).is_some();
            guard.catalog.remove(server_id);
            let affected = guard.recompute_resolved(epoch)?;
            (existed, affected)
        };
        if !affected.iter().any(|id| id == server_id) {
            affected.push(server_id.to_owned());
        }
        self.drop_stdio_handles(&affected).await;
        Ok(existed)
    }

    pub fn set_tool_disabled(&self, server_id: &str, tool_name: &str, disabled: bool) -> Result<u64, McpError> {
        let epoch = self.bump_epoch();
        let mut guard = self
            .state
            .write()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some(server) = guard.resolved.get_mut(server_id) else {
            return Err(McpError::ServerNotFound(server_id.to_owned()));
        };
        if disabled {
            server.config.disabled_tools.insert(tool_name.to_owned());
        } else {
            server.config.disabled_tools.remove(tool_name);
        }
        if let Some((cfg, _)) = guard.configured_things.get_mut(server_id) {
            if disabled {
                cfg.disabled_tools.insert(tool_name.to_owned());
            } else {
                cfg.disabled_tools.remove(tool_name);
            }
        }
        guard.rebuild_tool_index(epoch);
        Ok(epoch)
    }

    pub fn register_credential(
        &self,
        credential_id: impl Into<String>,
        thing_id: &ThingId,
        token_bytes: &[u8],
        expires_at_ms: Option<u64>,
    ) -> Result<McpCredentialRecord, McpError> {
        let cred_id = credential_id.into();
        if cred_id.trim().is_empty() {
            return Err(McpError::InvalidConfig("credential_id must not be empty".to_owned()));
        }
        let secret_id = self
            .vault
            .put(thing_id, token_bytes)
            .map_err(|err| McpError::Io(format!("vault put failed: {err}")))?;
        let record = McpCredentialRecord {
            credential_id: cred_id.clone(),
            thing_id: thing_id.clone(),
            secret_id,
            expires_at_ms,
            revoked: false,
        };
        let mut guard = self
            .state
            .write()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        guard.credentials.insert(cred_id, record.clone());
        Ok(record)
    }

    pub fn set_credential_expiry(&self, credential_id: &str, expires_at_ms: Option<u64>) -> Result<(), McpError> {
        let mut guard = self
            .state
            .write()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some(rec) = guard.credentials.get_mut(credential_id) else {
            return Err(McpError::CredentialMissing {
                server_id: "*".to_owned(),
                credential_id: credential_id.to_owned(),
            });
        };
        rec.expires_at_ms = expires_at_ms;
        Ok(())
    }

    pub async fn revoke_credential(&self, credential_id: &str) -> Result<usize, McpError> {
        let epoch = self.bump_epoch();
        let (secret_to_delete, affected_servers) = {
            let mut guard = self
                .state
                .write()
                .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
            let secret_to_delete = guard.credentials.get_mut(credential_id).map(|rec| {
                rec.revoked = true;
                (rec.thing_id.clone(), rec.secret_id.clone())
            });
            let affected: Vec<String> = guard
                .resolved
                .iter()
                .filter(|(_, s)| s.config.transport.credential_id() == Some(credential_id))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &affected {
                guard.catalog.remove(id);
            }
            guard.rebuild_tool_index(epoch);
            (secret_to_delete, affected)
        };
        if let Some((thing_id, secret_id)) = secret_to_delete {
            let _ = self.vault.delete(&thing_id, &secret_id);
        }
        self.drop_stdio_handles(&affected_servers).await;
        Ok(affected_servers.len())
    }

    pub fn child_pid(&self, server_id: &str) -> Option<u32> {
        self.live_stdio
            .try_lock()
            .ok()
            .and_then(|guard| guard.get(server_id).and_then(|h| h.pid))
    }

    pub fn list_servers(&self) -> Vec<McpServerSummary> {
        let pids: BTreeMap<String, Option<u32>> = self
            .live_stdio
            .try_lock()
            .map_or_default(|g| g.iter().map(|(k, v)| (k.clone(), v.pid)).collect());
        let Ok(guard) = self.state.read() else {
            return Vec::new();
        };
        guard
            .resolved
            .values()
            .map(|server| {
                let entry = guard.catalog.get(&server.config.id);
                let child_pid = pids.get(&server.config.id).copied().flatten();
                McpServerSummary {
                    id: server.config.id.clone(),
                    name: server.config.name.clone(),
                    namespace: server.namespace.clone(),
                    transport_kind: server.config.transport.kind_label().to_owned(),
                    enabled: server.config.enabled,
                    origin: server.origin.clone(),
                    connected: child_pid.is_some() || entry.is_some(),
                    child_pid,
                    tool_count: entry.map_or(0, |e| e.named_tools.len()),
                    schema_hash: entry.and_then(|e| e.schema_hash.clone()),
                    disabled_tools: server.config.disabled_tools.iter().cloned().collect(),
                }
            })
            .collect()
    }

    fn verify_server_authority(
        &self,
        guard: &McpState,
        server: &McpResolvedServer,
        now_ms: u64,
    ) -> Result<Option<String>, McpError> {
        if !server.config.enabled {
            return Err(McpError::ConfigRemoved {
                server_id: server.config.id.clone(),
            });
        }
        if !server.origin.trusted {
            return Err(McpError::TrustOrConsentDenied {
                server_id: server.config.id.clone(),
                reason: "project source is untrusted".to_owned(),
            });
        }
        if matches!(server.config.transport, McpTransportConfig::Stdio { .. }) && !server.origin.launch_consent {
            return Err(McpError::TrustOrConsentDenied {
                server_id: server.config.id.clone(),
                reason: "stdio server requires explicit launch consent".to_owned(),
            });
        }
        let Some(cred_id) = server.config.transport.credential_id() else {
            return Ok(None);
        };
        let Some(rec) = guard.credentials.get(cred_id) else {
            return Err(McpError::CredentialMissing {
                server_id: server.config.id.clone(),
                credential_id: cred_id.to_owned(),
            });
        };
        if rec.revoked {
            return Err(McpError::CredentialRevoked {
                server_id: server.config.id.clone(),
                credential_id: cred_id.to_owned(),
            });
        }
        if rec.expires_at_ms.is_some_and(|exp| now_ms >= exp) {
            return Err(McpError::CredentialExpired {
                server_id: server.config.id.clone(),
                credential_id: cred_id.to_owned(),
            });
        }
        let lease = self
            .vault
            .lease(&rec.thing_id, &rec.secret_id)
            .map_err(|_| McpError::CredentialRevoked {
                server_id: server.config.id.clone(),
                credential_id: cred_id.to_owned(),
            })?;
        let token = String::from_utf8(lease.expose().to_vec())
            .map_err(|_| McpError::InvalidConfig(format!("credential `{cred_id}` is not valid UTF-8")))?;
        Ok(Some(token))
    }

    pub fn discover_tools_warm(&self, now_ms: u64) -> Vec<McpNamedTool> {
        let Ok(guard) = self.state.read() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (server_id, server) in &guard.resolved {
            if self.verify_server_authority(&guard, server, now_ms).is_err() {
                continue;
            }
            if let Some(entry) = guard.catalog.get(server_id) {
                out.extend(entry.named_tools.iter().cloned());
            }
        }
        out
    }

    pub fn seed_warm_tools(&self, server_id: &str, raw_tools: Vec<McpToolSpec>) -> Result<McpRefreshReport, McpError> {
        let epoch = self.config_epoch();
        let mut guard = self
            .state
            .write()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some(server) = guard.resolved.get(server_id).cloned() else {
            return Err(McpError::ServerNotFound(server_id.to_owned()));
        };
        let new_hash = compute_schema_hash(&raw_tools);
        let prev_hash = guard.catalog.get(server_id).and_then(|e| e.schema_hash.clone());
        let schema_changed = prev_hash.as_deref() != Some(new_hash.as_str());
        let named = disambiguate_server_tools(&server, &raw_tools, epoch);
        guard.catalog.insert(
            server_id.to_owned(),
            CachedCatalogEntry {
                raw_tools,
                named_tools: named.clone(),
                schema_hash: Some(new_hash.clone()),
            },
        );
        guard.rebuild_tool_index(epoch);
        Ok(McpRefreshReport {
            server_id: server_id.to_owned(),
            tool_count: named.len(),
            schema_hash: new_hash,
            schema_changed,
            tools: named,
        })
    }

    async fn get_or_spawn_stdio(
        &self,
        server: &McpResolvedServer,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Arc<Mutex<StdioMcpClient>>, McpError> {
        if let Some(existing) = self.live_stdio.lock().await.get(&server.config.id) {
            return Ok(Arc::clone(&existing.client));
        }
        let client = spawn_stdio_for_server(server, timeout, cancel_rx).await?;
        let pid = client.child_pid();
        let client_arc = Arc::new(Mutex::new(client));
        self.live_stdio.lock().await.insert(
            server.config.id.clone(),
            LiveStdioHandle {
                client: Arc::clone(&client_arc),
                cancel_tx: watch::channel(false).0,
                pid,
            },
        );
        Ok(client_arc)
    }

    async fn dispatch_rpc(
        &self,
        server: &McpResolvedServer,
        bearer_token: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Value, McpError> {
        match &server.config.transport {
            McpTransportConfig::Stdio { .. } => {
                let client_arc = self.get_or_spawn_stdio(server, timeout, cancel_rx).await?;
                client_arc
                    .lock()
                    .await
                    .request(method, params, timeout, cancel_rx)
                    .await
            }
            McpTransportConfig::Http {
                url,
                headers,
                sse_enabled,
                ..
            } => {
                let endpoint = HttpRpcEndpoint {
                    server_id: &server.config.id,
                    url,
                    headers,
                    bearer_token,
                    sse_enabled: *sse_enabled,
                };
                endpoint.request(method, params, timeout, cancel_rx).await
            }
        }
    }

    fn load_authorized_server(
        &self,
        server_id: &str,
        now_ms: u64,
    ) -> Result<(McpResolvedServer, Option<String>), McpError> {
        let guard = self
            .state
            .read()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some(server) = guard.resolved.get(server_id).cloned() else {
            return Err(McpError::ServerNotFound(server_id.to_owned()));
        };
        let token = self.verify_server_authority(&guard, &server, now_ms)?;
        Ok((server, token))
    }

    fn recheck_server_and_tool(
        &self,
        server_id: &str,
        raw_tool_name: Option<&str>,
        now_ms: u64,
    ) -> Result<(), McpError> {
        let guard = self
            .state
            .read()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some(current) = guard.resolved.get(server_id) else {
            return Err(McpError::ConfigRemoved {
                server_id: server_id.to_owned(),
            });
        };
        if let Some(tool) = raw_tool_name
            && current.config.disabled_tools.contains(tool)
        {
            return Err(McpError::ToolDisabled {
                server_id: server_id.to_owned(),
                tool: tool.to_owned(),
            });
        }
        let _ = self.verify_server_authority(&guard, current, now_ms)?;
        Ok(())
    }

    fn resolve_call_target(&self, tool_name: &str, now_ms: u64) -> Result<ResolvedCallTarget, McpError> {
        let guard = self
            .state
            .read()
            .map_err(|_| McpError::Io("mcp state lock poisoned".to_owned()))?;
        let Some((server_id, raw_tool_name)) = guard.tool_index.get(tool_name).cloned() else {
            return Err(McpError::ToolNotFound {
                tool: tool_name.to_owned(),
            });
        };
        let Some(server) = guard.resolved.get(&server_id).cloned() else {
            return Err(McpError::ConfigRemoved { server_id });
        };
        if server.config.disabled_tools.contains(&raw_tool_name) {
            return Err(McpError::ToolDisabled {
                server_id,
                tool: raw_tool_name,
            });
        }
        let bearer_token = self.verify_server_authority(&guard, &server, now_ms)?;
        Ok(ResolvedCallTarget {
            server,
            raw_tool_name,
            bearer_token,
        })
    }

    pub async fn refresh_server(&self, server_id: &str, now_ms: u64) -> Result<McpRefreshReport, McpError> {
        let (server, token) = self.load_authorized_server(server_id, now_ms)?;
        let mut cancel_rx = self.cancel_channel_for(server_id);
        let timeout = Duration::from_millis(server.config.call_timeout_ms);
        let result = self
            .dispatch_rpc(
                &server,
                token.as_deref(),
                "tools/list",
                json!({}),
                timeout,
                &mut cancel_rx,
            )
            .await?;
        let raw_tools = parse_tools_list_result(server_id, &result)?;
        self.recheck_server_and_tool(server_id, None, now_ms)?;
        self.seed_warm_tools(server_id, raw_tools)
    }

    pub async fn call_tool(&self, req: McpToolCallRequest, now_ms: u64) -> Result<McpToolCallResult, McpError> {
        let current_epoch = self.config_epoch();
        if let Some(expected) = req.expected_epoch
            && expected != current_epoch
        {
            return Err(McpError::StaleConfigEpoch {
                expected,
                actual: current_epoch,
            });
        }
        let target = self.resolve_call_target(&req.tool_name, now_ms)?;
        let mut cancel_rx = self.cancel_channel_for(&target.server.config.id);
        let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(target.server.config.call_timeout_ms));
        let rpc_result = self
            .dispatch_rpc(
                &target.server,
                target.bearer_token.as_deref(),
                "tools/call",
                json!({ "name": target.raw_tool_name, "arguments": req.arguments }),
                timeout,
                &mut cancel_rx,
            )
            .await?;

        self.recheck_server_and_tool(&target.server.config.id, Some(&target.raw_tool_name), now_ms)?;
        Ok(McpToolCallResult {
            server_id: target.server.config.id,
            raw_tool_name: target.raw_tool_name,
            canonical_name: req.tool_name,
            content: rpc_result.get("content").cloned().unwrap_or_else(|| json!([])),
            is_error: rpc_result.get("isError").and_then(Value::as_bool).unwrap_or(false),
            structured_content: rpc_result
                .get("structuredContent")
                .or_else(|| rpc_result.get("structured_content"))
                .cloned(),
            config_epoch: self.config_epoch(),
        })
    }

    pub async fn shutdown_server(&self, server_id: &str) {
        self.drop_stdio_handles(&[server_id.to_owned()]).await;
    }

    pub async fn shutdown_all(&self) {
        let ids: Vec<String> = self.live_stdio.lock().await.keys().cloned().collect();
        self.drop_stdio_handles(&ids).await;
    }
}

async fn spawn_stdio_for_server(
    server: &McpResolvedServer,
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<StdioMcpClient, McpError> {
    let McpTransportConfig::Stdio {
        command,
        args,
        cwd,
        env_allowlist,
        extra_env,
    } = &server.config.transport
    else {
        return Err(McpError::InvalidConfig(format!(
            "server `{}` is not stdio",
            server.config.id
        )));
    };
    StdioMcpClient::spawn(
        StdioSpawnSpec {
            server_id: &server.config.id,
            command,
            args,
            cwd: cwd.as_deref(),
            env_allowlist,
            extra_env,
        },
        timeout,
        cancel_rx,
    )
    .await
}
