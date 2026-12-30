//! Out-of-process pinned Node host (`ThirdPartyNodeHost`) exclusively for third-party v1 JS/TS plugins.

use crate::js::protocol::{
    BridgeError, BridgeTxId, GuestFrame, MAX_BRIDGE_FRAME_BYTES, RefusalCode, decode_ndjson_frame, encode_ndjson_frame,
};
use crate::js::tx::{BridgeTxTable, DEFAULT_MAX_OPEN_TX};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{Mutex, RwLock};

pub const TRUSTED_PLUGINS_ENV: &str = "ULTRON_ROAM_TRUSTED_PLUGINS";
pub const GUEST_HOST_SCRIPT_ENV: &str = "ULTRON_ROAM_GUEST_HOST";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedThirdPartyPlugin {
    pub plugin_id: String,
    pub plugin_dir: PathBuf,
    pub generation: u64,
    pub pid: u32,
    pub manifest: Value,
    pub actions: Vec<String>,
    pub offers: Vec<String>,
    pub has_web: bool,
    pub web_entry: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionInvocationResult {
    pub result: Value,
    pub revision: u64,
    pub state: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferInvocationResult {
    pub result: Value,
    pub revision: u64,
    pub state: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcBenchReport {
    pub iterations: u32,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub mean_ms: f64,
}

pub struct GuestProcessHandle {
    pub plugin_id: String,
    pub plugin_dir: PathBuf,
    pub generation: u64,
    pub pid: u32,
    pub manifest: Value,
    pub actions: Vec<String>,
    pub offers: Vec<String>,
    pub has_web: bool,
    pub web_entry: Option<PathBuf>,
    pub tx_table: BridgeTxTable,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    child: Child,
    req_seq: u64,
}

impl GuestProcessHandle {
    pub fn summary(&self) -> LoadedThirdPartyPlugin {
        LoadedThirdPartyPlugin {
            plugin_id: self.plugin_id.clone(),
            plugin_dir: self.plugin_dir.clone(),
            generation: self.generation,
            pid: self.pid,
            manifest: self.manifest.clone(),
            actions: self.actions.clone(),
            offers: self.offers.clone(),
            has_web: self.has_web,
            web_entry: self.web_entry.clone(),
        }
    }

    async fn send_frame(&mut self, frame: &GuestFrame) -> Result<(), BridgeError> {
        let encoded = encode_ndjson_frame(frame)?;
        self.stdin
            .write_all(encoded.as_bytes())
            .await
            .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("write guest stdin failed: {err}")))?;
        self.stdin
            .flush()
            .await
            .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("flush guest stdin failed: {err}")))
    }

    async fn read_frame(&mut self) -> Result<GuestFrame, BridgeError> {
        let mut line = String::new();
        let read_bytes = self
            .stdout
            .read_line(&mut line)
            .await
            .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("read guest stdout failed: {err}")))?;
        if read_bytes == 0 {
            return Err(BridgeError::new(RefusalCode::Disposed, "guest process closed stdout"));
        }
        if read_bytes > MAX_BRIDGE_FRAME_BYTES {
            return Err(BridgeError::new(
                RefusalCode::MalformedFrame,
                format!("guest frame exceeded {MAX_BRIDGE_FRAME_BYTES} bytes"),
            ));
        }
        decode_ndjson_frame(&line)
    }

    async fn round_trip(&mut self, method: &str, params: Value) -> Result<Value, BridgeError> {
        self.req_seq = self.req_seq.saturating_add(1);
        let req_id = format!("g-{}", self.req_seq);
        self.send_frame(&GuestFrame::GuestRequest {
            id: req_id.clone(),
            method: method.to_owned(),
            params,
        })
        .await?;

        loop {
            match self.read_frame().await? {
                GuestFrame::HostRequest {
                    id,
                    method: host_method,
                    params: host_params,
                } => {
                    let resp = build_host_response(
                        id,
                        dispatch_host_bridge_request(&mut self.tx_table, self.generation, &host_method, &host_params),
                    );
                    self.send_frame(&resp).await?;
                }
                GuestFrame::GuestResponse { id, ok, result, error } => {
                    return finish_guest_response(&req_id, id, ok, result, error);
                }
                other => {
                    return Err(BridgeError::new(
                        RefusalCode::MalformedFrame,
                        format!("unexpected guest frame variant: {other:?}"),
                    ));
                }
            }
        }
    }

    async fn dispose_child(&mut self) {
        self.tx_table.dispose();
        let _ = self
            .round_trip("dispose", json!({ "generation": self.generation }))
            .await;
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

fn build_host_response(id: String, reply: Result<Value, BridgeError>) -> GuestFrame {
    match reply {
        Ok(result) => GuestFrame::HostResponse {
            id,
            ok: true,
            result: Some(result),
            error: None,
        },
        Err(err) => GuestFrame::HostResponse {
            id,
            ok: false,
            result: None,
            error: Some(err),
        },
    }
}

fn finish_guest_response(
    expected_id: &str,
    actual_id: Option<String>,
    ok: bool,
    result: Option<Value>,
    error: Option<BridgeError>,
) -> Result<Value, BridgeError> {
    if actual_id.as_deref() != Some(expected_id) {
        return Err(BridgeError::new(
            RefusalCode::MalformedFrame,
            format!("unexpected response id {actual_id:?}, expected {expected_id}"),
        ));
    }
    if ok {
        return Ok(result.unwrap_or(Value::Null));
    }
    Err(error.unwrap_or_else(|| BridgeError::new(RefusalCode::Internal, "guest failed")))
}

pub fn dispatch_host_bridge_request(
    tx_table: &mut BridgeTxTable,
    default_generation: u64,
    method: &str,
    params: &Value,
) -> Result<Value, BridgeError> {
    let tx_id = BridgeTxId(params.get("txId").and_then(Value::as_u64).unwrap_or(0));
    let generation = params
        .get("generation")
        .and_then(Value::as_u64)
        .unwrap_or(default_generation);
    match method {
        "bridge_read" => {
            let key = params.get("key").and_then(Value::as_str).unwrap_or_default();
            Ok(json!({ "value": tx_table.read(tx_id, generation, key)? }))
        }
        "bridge_call" => dispatch_bridge_call(tx_table, tx_id, generation, params),
        other => Err(BridgeError::new(
            RefusalCode::UnsupportedModule,
            format!("unknown host bridge method \"{other}\""),
        )),
    }
}

fn dispatch_bridge_call(
    tx_table: &mut BridgeTxTable,
    tx_id: BridgeTxId,
    generation: u64,
    params: &Value,
) -> Result<Value, BridgeError> {
    let op = params.get("op").and_then(Value::as_str).unwrap_or_default();
    if op == "set"
        && let Some(args) = params.get("args")
        && let Some(key) = args.get("key").and_then(Value::as_str)
    {
        let value = args.get("value").cloned().unwrap_or(Value::Null);
        tx_table.stage_write(tx_id, generation, key.to_owned(), value.clone())?;
        return Ok(json!({ "ok": true, "key": key, "value": value }));
    }
    Ok(json!({ "ok": true, "op": op }))
}

fn read_file_blocking(path: PathBuf) -> Result<String, BridgeError> {
    std::fs::read_to_string(&path).map_err(|err| {
        BridgeError::new(
            RefusalCode::Internal,
            format!("failed to read {}: {err}", path.display()),
        )
    })
}

fn read_validated_manifest_blocking(plugin_dir: PathBuf) -> Result<(String, Value), BridgeError> {
    let manifest_path = plugin_dir.join("plugin.json");
    let raw_manifest = std::fs::read_to_string(&manifest_path).map_err(|err| {
        BridgeError::new(
            RefusalCode::MalformedFrame,
            format!("cannot read {}: {err}", manifest_path.display()),
        )
    })?;
    let manifest: Value = serde_json::from_str(&raw_manifest).map_err(|err| {
        BridgeError::new(
            RefusalCode::MalformedFrame,
            format!("invalid plugin.json in {}: {err}", plugin_dir.display()),
        )
    })?;
    let plugin_id = manifest
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| BridgeError::new(RefusalCode::MalformedFrame, "plugin.json missing string name"))?
        .to_owned();
    if plugin_id == "pi" || plugin_id.starts_with("pi.") {
        return Err(BridgeError::new(
            RefusalCode::ReservedNamespace,
            format!("third-party plugin cannot claim reserved namespace \"{plugin_id}\""),
        ));
    }
    Ok((plugin_id, manifest))
}

struct SpawnGuestConfig<'a> {
    node_bin: &'a Path,
    guest_host_script: &'a Path,
    plugin_id: String,
    plugin_dir: PathBuf,
    generation: u64,
    manifest: Value,
    max_open_tx: usize,
}

fn spawn_guest_handle(cfg: SpawnGuestConfig<'_>) -> Result<GuestProcessHandle, BridgeError> {
    let mut child = Command::new(cfg.node_bin)
        .arg(cfg.guest_host_script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("failed to spawn node guest: {err}")))?;
    let pid = child.id().unwrap_or(0);
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| BridgeError::new(RefusalCode::Internal, "guest stdin pipe unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| BridgeError::new(RefusalCode::Internal, "guest stdout pipe unavailable"))?;
    Ok(GuestProcessHandle {
        plugin_id: cfg.plugin_id,
        plugin_dir: cfg.plugin_dir,
        generation: cfg.generation,
        pid,
        manifest: cfg.manifest,
        actions: Vec::new(),
        offers: Vec::new(),
        has_web: false,
        web_entry: None,
        tx_table: BridgeTxTable::new(cfg.generation, cfg.max_open_tx),
        stdin,
        stdout: BufReader::new(stdout),
        child,
        req_seq: 0,
    })
}

pub struct ThirdPartyNodeHost {
    node_bin: PathBuf,
    guest_host_script: PathBuf,
    max_open_tx: usize,
    spawn_count: AtomicU64,
    guests: RwLock<BTreeMap<String, Arc<Mutex<GuestProcessHandle>>>>,
}

impl ThirdPartyNodeHost {
    pub fn new(guest_host_script: PathBuf) -> Self {
        Self {
            node_bin: PathBuf::from("node"),
            guest_host_script,
            max_open_tx: DEFAULT_MAX_OPEN_TX,
            spawn_count: AtomicU64::new(0),
            guests: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn discover() -> Result<Self, BridgeError> {
        let script = resolve_guest_host_script()?;
        Ok(Self::new(script))
    }

    pub fn with_max_open_tx(mut self, max_open_tx: usize) -> Self {
        self.max_open_tx = max_open_tx.max(1);
        self
    }

    pub fn spawn_count(&self) -> u64 {
        self.spawn_count.load(Ordering::Relaxed)
    }

    pub async fn load_plugin_dir(&self, plugin_dir: &Path) -> Result<LoadedThirdPartyPlugin, BridgeError> {
        let handle = self.stage_plugin_dir(plugin_dir, 1).await?;
        let (summary, superseded) = self.swap_staged_guest(handle).await;
        if let Some(old) = superseded {
            old.lock().await.dispose_child().await;
        }
        Ok(summary)
    }

    pub async fn stage_plugin_dir(
        &self,
        plugin_dir: &Path,
        generation: u64,
    ) -> Result<GuestProcessHandle, BridgeError> {
        let dir_owned = plugin_dir.to_path_buf();
        let (plugin_id, manifest) = tokio::task::spawn_blocking(move || read_validated_manifest_blocking(dir_owned))
            .await
            .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("manifest task failed: {err}")))??;

        let mut handle = spawn_guest_handle(SpawnGuestConfig {
            node_bin: &self.node_bin,
            guest_host_script: &self.guest_host_script,
            plugin_id: plugin_id.clone(),
            plugin_dir: plugin_dir.to_path_buf(),
            generation,
            manifest,
            max_open_tx: self.max_open_tx,
        })?;
        self.spawn_count.fetch_add(1, Ordering::Relaxed);

        let loaded = match handle
            .round_trip(
                "load_plugin",
                json!({
                    "pluginDir": plugin_dir,
                    "pluginId": plugin_id,
                    "generation": handle.generation,
                }),
            )
            .await
        {
            Ok(val) => val,
            Err(err) => {
                handle.dispose_child().await;
                return Err(err);
            }
        };

        handle.actions = extract_string_array(&loaded, "actions");
        handle.offers = extract_string_array(&loaded, "offers");
        handle.has_web = loaded.get("hasWeb").and_then(Value::as_bool).unwrap_or(false);
        handle.web_entry = loaded.get("webEntry").and_then(Value::as_str).map(PathBuf::from);
        Ok(handle)
    }

    pub async fn swap_staged_guest(
        &self,
        handle: GuestProcessHandle,
    ) -> (LoadedThirdPartyPlugin, Option<Arc<Mutex<GuestProcessHandle>>>) {
        let summary = handle.summary();
        let mut guard = self.guests.write().await;
        let previous = guard.insert(summary.plugin_id.clone(), Arc::new(Mutex::new(handle)));
        (summary, previous)
    }

    pub async fn dispose_staged_guest(mut handle: GuestProcessHandle) {
        handle.dispose_child().await;
    }

    pub async fn dispose_superseded_guest(handle: Arc<Mutex<GuestProcessHandle>>) {
        handle.lock().await.dispose_child().await;
    }

    pub async fn plugin_dir_of(&self, plugin_id: &str) -> Option<PathBuf> {
        let guard = self.guests.read().await;
        let guest = guard.get(plugin_id)?.clone();
        drop(guard);
        let dir = guest.lock().await.plugin_dir.clone();
        Some(dir)
    }

    pub async fn invoke_action(
        &self,
        plugin_id: &str,
        action: &str,
        payload: Value,
    ) -> Result<ActionInvocationResult, BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let mut handle = guest.lock().await;
        let generation = handle.generation;
        let tx_id = handle.tx_table.begin_tx(generation)?;
        let call_res = handle
            .round_trip(
                "invoke_action",
                json!({
                    "action": action,
                    "payload": payload,
                    "txId": tx_id.0,
                    "generation": generation,
                }),
            )
            .await;
        match call_res {
            Ok(val) => {
                let revision = handle.tx_table.commit_tx(tx_id, generation)?;
                let (_, state) = handle.tx_table.snapshot_state();
                Ok(ActionInvocationResult {
                    result: val.get("result").cloned().unwrap_or(Value::Null),
                    revision,
                    state,
                })
            }
            Err(err) => {
                let _ = handle.tx_table.abort_tx(tx_id);
                Err(err)
            }
        }
    }

    pub async fn invoke_offer(
        &self,
        plugin_id: &str,
        offer: &str,
        payload: Value,
    ) -> Result<OfferInvocationResult, BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let mut handle = guest.lock().await;
        let generation = handle.generation;
        let tx_id = handle.tx_table.begin_tx(generation)?;
        let call_res = handle
            .round_trip(
                "invoke_offer",
                json!({
                    "offer": offer,
                    "payload": payload,
                    "txId": tx_id.0,
                    "generation": generation,
                }),
            )
            .await;
        match call_res {
            Ok(val) => {
                let revision = handle.tx_table.commit_tx(tx_id, generation)?;
                let (_, state) = handle.tx_table.snapshot_state();
                Ok(OfferInvocationResult {
                    result: val.get("result").cloned().unwrap_or(Value::Null),
                    revision,
                    state,
                })
            }
            Err(err) => {
                let _ = handle.tx_table.abort_tx(tx_id);
                Err(err)
            }
        }
    }

    pub async fn run_ipc_benchmark(&self, plugin_id: &str, iterations: u32) -> Result<IpcBenchReport, BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let mut handle = guest.lock().await;
        let generation = handle.generation;
        let tx_id = handle.tx_table.begin_tx(generation)?;
        let res = handle
            .round_trip(
                "bench_ipc",
                json!({
                    "iterations": iterations,
                    "txId": tx_id.0,
                    "generation": generation,
                }),
            )
            .await;
        match res {
            Ok(val) => {
                let _ = handle.tx_table.commit_tx(tx_id, generation)?;
                serde_json::from_value::<IpcBenchReport>(val)
                    .map_err(|err| BridgeError::new(RefusalCode::MalformedFrame, format!("bad bench report: {err}")))
            }
            Err(err) => {
                let _ = handle.tx_table.abort_tx(tx_id);
                Err(err)
            }
        }
    }

    pub async fn plugin_state(&self, plugin_id: &str) -> Result<(u64, BTreeMap<String, Value>), BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let handle = guest.lock().await;
        Ok(handle.tx_table.snapshot_state())
    }

    pub async fn read_web_bundle(&self, plugin_id: &str) -> Result<String, BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let web_path = {
            let handle = guest.lock().await;
            handle.web_entry.clone().ok_or_else(|| {
                BridgeError::new(
                    RefusalCode::UnsupportedModule,
                    format!("plugin \"{plugin_id}\" does not expose a web facet"),
                )
            })?
        };
        tokio::task::spawn_blocking(move || read_file_blocking(web_path))
            .await
            .map_err(|err| BridgeError::new(RefusalCode::Internal, format!("read web bundle task failed: {err}")))?
    }

    pub async fn list_plugins(&self) -> Vec<LoadedThirdPartyPlugin> {
        let handles: Vec<Arc<Mutex<GuestProcessHandle>>> = self.guests.read().await.values().cloned().collect();
        let mut out = Vec::with_capacity(handles.len());
        for handle in handles {
            out.push(handle.lock().await.summary());
        }
        out
    }

    pub async fn dispose_plugin(&self, plugin_id: &str) -> Result<(), BridgeError> {
        let guest = self.lookup_guest(plugin_id).await?;
        let mut handle = guest.lock().await;
        handle.dispose_child().await;
        Ok(())
    }

    pub async fn dispose_all(&self) {
        let handles: Vec<Arc<Mutex<GuestProcessHandle>>> = {
            let mut guard = self.guests.write().await;
            std::mem::take(&mut *guard).into_values().collect()
        };
        for handle in handles {
            handle.lock().await.dispose_child().await;
        }
    }

    async fn lookup_guest(&self, plugin_id: &str) -> Result<Arc<Mutex<GuestProcessHandle>>, BridgeError> {
        let guard = self.guests.read().await;
        guard.get(plugin_id).cloned().ok_or_else(|| {
            BridgeError::new(
                RefusalCode::UnsupportedModule,
                format!("third-party plugin \"{plugin_id}\" is not loaded"),
            )
        })
    }
}

fn extract_string_array(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map_or_default(|arr| arr.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
}

const INSTALLED_GUEST_HOST_CANDIDATES: [&str; 2] = [
    "../share/ultron-roam/roam-sdk/src/node/guest-host.mjs",
    "share/ultron-roam/roam-sdk/src/node/guest-host.mjs",
];

fn probe_installed_guest_host(exe_dir: &Path) -> Option<PathBuf> {
    INSTALLED_GUEST_HOST_CANDIDATES
        .iter()
        .map(|rel| exe_dir.join(rel))
        .find(|candidate| candidate.is_file())
}

pub fn resolve_guest_host_script() -> Result<PathBuf, BridgeError> {
    let explicit = std::env::var_os(GUEST_HOST_SCRIPT_ENV).map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    resolve_guest_host_script_from(
        explicit.as_deref(),
        exe_dir.as_deref(),
        cwd.as_deref(),
        Some(Path::new(env!("CARGO_MANIFEST_DIR"))),
    )
}

pub fn resolve_guest_host_script_from(
    explicit: Option<&Path>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
    manifest_dir: Option<&Path>,
) -> Result<PathBuf, BridgeError> {
    if let Some(p) = explicit.filter(|p| p.is_file()) {
        return Ok(p.to_path_buf());
    }
    if let Some(found) = exe_dir.and_then(probe_installed_guest_host) {
        return Ok(found);
    }
    let rel = Path::new("packages/roam-sdk/src/node/guest-host.mjs");
    let found = [cwd, exe_dir, manifest_dir]
        .into_iter()
        .flatten()
        .flat_map(Path::ancestors)
        .map(|ancestor| ancestor.join(rel))
        .find(|candidate| candidate.is_file());
    found.ok_or_else(|| {
        BridgeError::new(
            RefusalCode::UnsupportedModule,
            "cannot locate packages/roam-sdk/src/node/guest-host.mjs; set ULTRON_ROAM_GUEST_HOST",
        )
    })
}

pub fn trusted_plugin_dirs_from_env() -> Vec<PathBuf> {
    let Ok(raw) = std::env::var(TRUSTED_PLUGINS_ENV) else {
        return Vec::new();
    };
    raw.split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect()
}
