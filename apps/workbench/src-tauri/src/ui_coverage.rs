use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{AppState, resolve_repo, run_blocking};

const EXPECTED_REPORT_VERSION: u32 = 1;
const EXPECTED_ENGINE: &str = "flashwright";
const EXPECTED_PROPERTIES_ENGINE: &str = "bombadil";
const EXPECTED_SCOPE: &str = "working-copy";
const EXPECTED_TRACE_BASENAME: &str = "trace.bombadil";
const MAX_REPORT_BYTES: u64 = 10 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TRACE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_BASENAME_LEN: usize = 180;
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const DEFAULT_RUN_TIMEOUT: Duration = Duration::from_secs(300);
const PROPERTIES_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const TRUSTED_SYSTEM_BINS: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiCoverageProfile {
    Openmouth,
    Generic,
}

impl UiCoverageProfile {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "openmouth" => Ok(Self::Openmouth),
            "generic" => Ok(Self::Generic),
            other => Err(format!(
                "unsupported UI coverage profile `{other}` (expected `openmouth` or `generic`)"
            )),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Openmouth => "openmouth",
            Self::Generic => "generic",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiCoverageRouteStatus {
    Captured,
    Redirected,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiCoverageState {
    pub name: String,
    pub image: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiCoverageRoute {
    pub path: String,
    pub source: String,
    pub status: UiCoverageRouteStatus,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub states: Vec<UiCoverageState>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiCoverageReport {
    pub version: u32,
    pub engine: String,
    pub profile: String,
    pub scope: String,
    pub started_at: String,
    pub routes: Vec<UiCoverageRoute>,
    pub gaps: Vec<String>,
    pub repo_path: String,
    pub repo_name: String,
    pub repo_identity: String,
    pub source_fingerprint: String,
    pub current_source_fingerprint: String,
    pub working_copy_changed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCoverageReport {
    version: u32,
    engine: String,
    profile: String,
    scope: String,
    started_at: String,
    routes: Vec<UiCoverageRoute>,
    #[serde(default)]
    gaps: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LatestCoveragePointer {
    version: u32,
    run_dir_name: String,
    repo_path: String,
    repo_name: String,
    repo_identity: String,
    source_fingerprint: String,
}

#[derive(Clone, Debug)]
struct RepoContext {
    canonical_path: PathBuf,
    repo_name: String,
    repo_identity: String,
    repo_slug: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiPropertyRunStatus {
    Passed,
    Violated,
    Inconclusive,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiPropertyStatus {
    Passed,
    Violated,
    Inconclusive,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPropertyEntry {
    pub name: String,
    pub status: UiPropertyStatus,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPropertiesReport {
    pub version: u32,
    pub engine: String,
    pub profile: String,
    pub scope: String,
    pub status: UiPropertyRunStatus,
    pub actions: u64,
    pub properties: Vec<UiPropertyEntry>,
    pub trace: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPropertiesReport {
    version: u32,
    engine: String,
    profile: String,
    scope: String,
    status: UiPropertyRunStatus,
    actions: u64,
    properties: Vec<UiPropertyEntry>,
    trace: Option<String>,
    notes: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunnerMode {
    Coverage,
    Properties,
}

#[derive(Clone, Debug)]
struct RunnerConfig {
    node_bin: PathBuf,
    script_path: PathBuf,
    timeout: Duration,
    ui_tools_dir: Option<PathBuf>,
    bombadil_bin: Option<PathBuf>,
}

struct PreparedRunPaths {
    base_dir: PathBuf,
    run_dir_name: String,
    out_dir: PathBuf,
    scratch_root: PathBuf,
    isolated_home: PathBuf,
    isolated_tmp: PathBuf,
    isolated_cache: PathBuf,
}

impl Drop for PreparedRunPaths {
    fn drop(&mut self) {
        if let Err(err) = fs::remove_dir_all(&self.scratch_root)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!(
                "ui_coverage: failed to clean scratch dir {}: {err}",
                self.scratch_root.display()
            );
        }
    }
}

#[derive(Default)]
pub struct ActiveCoverageRuns {
    active_repo: Mutex<Option<PathBuf>>,
}

struct CoverageRunGuard<'a> {
    runs: &'a ActiveCoverageRuns,
}

impl ActiveCoverageRuns {
    fn try_acquire(&self, repo: &Path) -> Result<CoverageRunGuard<'_>, String> {
        let mut guard = self.active_repo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return Err("A UI coverage exploration is already running. Wait for it to finish.".to_string());
        }
        *guard = Some(repo.to_path_buf());
        Ok(CoverageRunGuard { runs: self })
    }
}

impl Drop for CoverageRunGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .runs
            .active_repo
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = None;
    }
}

pub fn trusted_runner_script() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../capture/scenarios/run.mjs")
}

#[tauri::command]
pub async fn run_ui_coverage(
    repo_path: Option<String>,
    profile: String,
    state: tauri::State<'_, AppState>,
) -> Result<UiCoverageReport, String> {
    let parsed_profile = UiCoverageProfile::parse(&profile)?;
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    let active_runs = Arc::clone(&state.ui_coverage_runs);

    run_blocking(move || {
        let config = build_trusted_runner_config(DEFAULT_RUN_TIMEOUT)?;
        run_ui_coverage_with_config(&repo, &agent_dir, parsed_profile, &active_runs, &config)
    })
    .await
}

#[tauri::command]
pub async fn run_ui_properties(
    repo_path: Option<String>,
    profile: String,
    state: tauri::State<'_, AppState>,
) -> Result<UiPropertiesReport, String> {
    let parsed_profile = UiCoverageProfile::parse(&profile)?;
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    let active_runs = Arc::clone(&state.ui_coverage_runs);

    run_blocking(move || {
        let config = build_trusted_runner_config(PROPERTIES_TIMEOUT)?;
        run_ui_properties_with_config(&repo, &agent_dir, parsed_profile, &active_runs, &config)
    })
    .await
}

#[tauri::command]
pub async fn latest_ui_coverage(
    repo_path: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Option<UiCoverageReport>, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || load_latest_ui_coverage_sync(&repo, &agent_dir)).await
}

fn build_trusted_runner_config(timeout: Duration) -> Result<RunnerConfig, String> {
    let script_path = validate_runner_script(&trusted_runner_script())?;
    let node_bin = resolve_trusted_node()?;
    Ok(RunnerConfig {
        node_bin,
        script_path,
        timeout,
        ui_tools_dir: resolve_ui_tools_dir(std::env::var_os("ULTRON_UI_TOOLS_DIR").as_deref()),
        bombadil_bin: resolve_bombadil_bin(std::env::var_os("ULTRON_BOMBADIL_BIN").as_deref()),
    })
}

fn validate_runner_script(script_path: &Path) -> Result<PathBuf, String> {
    let canonical = fs::canonicalize(script_path)
        .map_err(|_| format!("Trusted UI coverage runner is missing at {}", script_path.display()))?;
    let meta = fs::metadata(&canonical).map_err(|err| format!("Failed to inspect UI coverage runner: {err}"))?;
    if !meta.is_file() {
        return Err("Trusted UI coverage runner path is not a file".to_string());
    }
    Ok(canonical)
}

fn resolve_repo_context(repo: &Path) -> Result<RepoContext, String> {
    let canonical_path = fs::canonicalize(repo)
        .map_err(|err| format!("Target repository not accessible ({}): {err}", repo.display()))?;
    let meta = fs::metadata(&canonical_path).map_err(|err| format!("Failed to inspect target repository: {err}"))?;
    if !meta.is_dir() {
        return Err(format!(
            "Target repository path is not a directory: {}",
            canonical_path.display()
        ));
    }
    let repo_name = canonical_path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("repo")
        .to_string();
    let repo_identity = workbench::review::git::repo_identity(&canonical_path);
    let repo_slug = sanitize_repo_slug(&repo_identity);
    Ok(RepoContext {
        canonical_path,
        repo_name,
        repo_identity,
        repo_slug,
    })
}

pub fn sanitize_repo_slug(identity: &str) -> String {
    let mut slug = String::with_capacity(identity.len().min(96));
    for ch in identity.chars() {
        if slug.len() >= 96 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            slug.push(ch);
        } else {
            slug.push('_');
        }
    }
    let trimmed = slug.trim_matches(|ch| ch == '_' || ch == '-');
    if trimmed.is_empty() {
        "repo".to_string()
    } else {
        trimmed.to_string()
    }
}

fn repo_coverage_base_dir(agent_dir: &Path, repo_slug: &str) -> PathBuf {
    agent_dir.join("ui-coverage").join(repo_slug)
}

fn create_private_dir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|err| format!("Failed to create private directory {}: {err}", path.display()))?;
    set_private_dir_mode(path)
}

#[cfg(unix)]
fn set_private_dir_mode(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| format!("Failed to secure directory {}: {err}", path.display()))
}

#[cfg(not(unix))]
fn set_private_dir_mode(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn set_private_file_mode(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|err| format!("Failed to secure file {}: {err}", path.display()))
}

#[cfg(not(unix))]
fn set_private_file_mode(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn next_unique_run_name() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|dur| dur.as_millis())
        .unwrap_or(0);
    let seq = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("run-{millis}-{}-{seq}", std::process::id())
}

fn prepare_run_paths(agent_dir: &Path, repo_slug: &str, runs_subdir: &str) -> Result<PreparedRunPaths, String> {
    let base_dir = repo_coverage_base_dir(agent_dir, repo_slug);
    let run_dir_name = next_unique_run_name();
    let scratch_root = base_dir.join("scratch").join(&run_dir_name);
    let paths = PreparedRunPaths {
        out_dir: base_dir.join(runs_subdir).join(&run_dir_name),
        isolated_home: scratch_root.join("home"),
        isolated_tmp: scratch_root.join("tmp"),
        isolated_cache: scratch_root.join("cache"),
        base_dir,
        run_dir_name,
        scratch_root,
    };

    for dir in [
        &paths.base_dir,
        &paths.out_dir,
        &paths.isolated_home,
        &paths.isolated_tmp,
        &paths.isolated_cache,
    ] {
        create_private_dir(dir)?;
    }
    set_private_dir_mode(&paths.base_dir.join(runs_subdir))?;
    set_private_dir_mode(&paths.scratch_root)?;

    Ok(paths)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn collect_node_search_dirs() -> Vec<PathBuf> {
    let mut direct_dirs = Vec::new();
    let mut shim_dirs = Vec::new();

    if let Some(raw_path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&raw_path) {
            let dir_str = dir.to_string_lossy();
            if !dir.is_absolute() || dir_str.contains("node_modules") {
                continue;
            }
            if dir_str.contains("/shims") {
                shim_dirs.push(dir);
            } else {
                direct_dirs.push(dir);
            }
        }
    }

    for standard_bin in ["/usr/local/bin", "/usr/bin", "/opt/homebrew/bin"] {
        direct_dirs.push(PathBuf::from(standard_bin));
    }
    direct_dirs.extend(shim_dirs);
    direct_dirs
}

fn resolve_trusted_node() -> Result<PathBuf, String> {
    for dir in collect_node_search_dirs() {
        let candidate = dir.join("node");
        if is_executable_file(&candidate)
            && let Ok(canonical) = fs::canonicalize(&candidate)
            && is_executable_file(&canonical)
        {
            return Ok(canonical);
        }
    }

    Err("Could not locate a trusted Node.js binary on an absolute PATH".to_string())
}

fn build_trusted_path_env(node_bin: &Path) -> Result<String, String> {
    let node_dir = node_bin
        .parent()
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| "Resolved Node.js binary has no absolute parent directory".to_string())?;

    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for candidate in std::iter::once(node_dir.to_path_buf()).chain(TRUSTED_SYSTEM_BINS.iter().map(PathBuf::from)) {
        if candidate.is_absolute() && candidate.is_dir() && seen.insert(candidate.clone()) {
            dirs.push(candidate);
        }
    }

    std::env::join_paths(&dirs)
        .map_err(|err| format!("Failed to construct trusted PATH: {err}"))?
        .into_string()
        .map_err(|_| "Trusted PATH contains non-UTF-8 characters".to_string())
}

fn detect_playwright_browsers_dir() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH") {
        let explicit = PathBuf::from(raw);
        if explicit.is_absolute() && explicit.is_dir() {
            return Some(explicit);
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    if !home.is_absolute() {
        return None;
    }
    for rel in [".cache/ms-playwright", "Library/Caches/ms-playwright"] {
        let candidate = home.join(rel);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

fn resolve_ui_tools_dir(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    (path.is_absolute() && path.is_dir()).then_some(path)
}

fn resolve_bombadil_bin(raw: Option<&OsStr>) -> Option<PathBuf> {
    let raw = raw?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return None;
    }
    let canonical = fs::canonicalize(&path).ok()?;
    (canonical.is_absolute() && is_executable_file(&canonical)).then_some(canonical)
}

fn terminate_child(child: &mut Child) {
    if let Err(err) = child.kill() {
        eprintln!("ui_coverage: failed to kill runner process: {err}");
    }
    if let Err(err) = child.wait() {
        eprintln!("ui_coverage: failed to reap runner process: {err}");
    }
}

fn format_exit_code(status: std::process::ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "signal".to_string(), |val| val.to_string())
}

fn wait_for_child_exit(
    child: &mut Child,
    timeout: Duration,
    timeout_message: &str,
) -> Result<std::process::ExitStatus, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child(child);
                    return Err(timeout_message.to_string());
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(err) => {
                terminate_child(child);
                return Err(format!("Failed while waiting for UI coverage runner: {err}"));
            }
        }
    }
}

fn wait_for_child(child: &mut Child, timeout: Duration) -> Result<(), String> {
    let status = wait_for_child_exit(
        child,
        timeout,
        "UI coverage exploration timed out before producing a report",
    )?;
    if status.success() {
        return Ok(());
    }
    let code = format_exit_code(status);
    Err(format!("UI coverage runner failed (exit {code})"))
}

pub fn validate_safe_png_basename(name: &str) -> Result<(), String> {
    if name.len() < 5 || name.len() > MAX_BASENAME_LEN {
        return Err("Invalid screenshot filename length".to_string());
    }
    if name.starts_with('.') || name.contains("..") || !name.ends_with(".png") {
        return Err(format!("Unsafe screenshot filename `{name}`"));
    }
    let valid_chars = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_chars {
        return Err(format!("Unsafe characters in screenshot filename `{name}`"));
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err(format!("Screenshot filename must be a single basename: `{name}`")),
    }
}

fn validate_safe_run_dir_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_BASENAME_LEN || name.starts_with('.') || name.contains("..") {
        return Err("Invalid stored UI coverage run directory name".to_string());
    }
    let valid_chars = name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    if !valid_chars {
        return Err("Unsafe characters in stored UI coverage run directory name".to_string());
    }
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(()),
        _ => Err("Stored UI coverage run directory must be a single basename".to_string()),
    }
}

fn validate_and_resolve_png(canonical_out_dir: &Path, raw_image: &str) -> Result<String, String> {
    validate_safe_png_basename(raw_image)?;
    let candidate = canonical_out_dir.join(raw_image);
    let sym_meta =
        fs::symlink_metadata(&candidate).map_err(|_| format!("Referenced screenshot is missing: `{raw_image}`"))?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err(format!("Referenced screenshot is not a regular file: `{raw_image}`"));
    }
    if sym_meta.len() < PNG_SIGNATURE.len() as u64 || sym_meta.len() > MAX_IMAGE_BYTES {
        return Err(format!("Referenced screenshot has invalid size: `{raw_image}`"));
    }

    let canonical_image =
        fs::canonicalize(&candidate).map_err(|_| format!("Could not resolve screenshot path: `{raw_image}`"))?;
    if canonical_image.parent() != Some(canonical_out_dir) {
        return Err(format!("Screenshot escapes private run directory: `{raw_image}`"));
    }

    let mut file = File::open(&canonical_image).map_err(|_| format!("Could not open screenshot: `{raw_image}`"))?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)
        .map_err(|_| format!("Could not read PNG header: `{raw_image}`"))?;
    if header != PNG_SIGNATURE {
        return Err(format!("Screenshot is not a valid PNG file: `{raw_image}`"));
    }

    Ok(canonical_image.to_string_lossy().into_owned())
}

fn validate_route_entry(canonical_out_dir: &Path, route: UiCoverageRoute) -> Result<UiCoverageRoute, String> {
    if route.path.trim().is_empty() {
        return Err("report.json contains a route with an empty path".to_string());
    }
    let mut validated_states = Vec::with_capacity(route.states.len());
    for state in route.states {
        if state.name.trim().is_empty() {
            return Err(format!("Route `{}` has a state with an empty name", route.path));
        }
        let resolved_image = validate_and_resolve_png(canonical_out_dir, &state.image)?;
        validated_states.push(UiCoverageState {
            name: state.name,
            image: resolved_image,
        });
    }
    Ok(UiCoverageRoute {
        path: route.path,
        source: route.source,
        status: route.status,
        reason: route.reason,
        states: validated_states,
    })
}

fn parse_raw_report_file(canonical_out_dir: &Path) -> Result<RawCoverageReport, String> {
    let report_path = canonical_out_dir.join("report.json");
    let sym_meta =
        fs::symlink_metadata(&report_path).map_err(|_| "UI coverage runner did not produce report.json".to_string())?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err("report.json must be a regular file".to_string());
    }
    if sym_meta.len() > MAX_REPORT_BYTES {
        return Err("report.json exceeds maximum allowed size".to_string());
    }
    let raw_text = fs::read_to_string(&report_path).map_err(|err| format!("Failed to read report.json: {err}"))?;
    serde_json::from_str(&raw_text).map_err(|err| format!("Invalid report.json payload: {err}"))
}

fn validate_raw_report_header(
    raw: &RawCoverageReport,
    expected_profile: Option<UiCoverageProfile>,
) -> Result<UiCoverageProfile, String> {
    if raw.version != EXPECTED_REPORT_VERSION {
        return Err(format!(
            "Unsupported report.json version {} (expected {EXPECTED_REPORT_VERSION})",
            raw.version
        ));
    }
    if raw.engine != EXPECTED_ENGINE {
        return Err(format!(
            "Unsupported UI coverage engine `{}` (expected `{EXPECTED_ENGINE}`)",
            raw.engine
        ));
    }
    let parsed_profile = UiCoverageProfile::parse(&raw.profile)?;
    if let Some(expected) = expected_profile
        && parsed_profile != expected
    {
        return Err(format!(
            "Report profile `{}` does not match requested profile `{}`",
            parsed_profile.as_str(),
            expected.as_str()
        ));
    }
    if raw.scope != EXPECTED_SCOPE {
        return Err(format!(
            "Unsupported UI coverage scope `{}` (expected `{EXPECTED_SCOPE}`)",
            raw.scope
        ));
    }
    if raw.started_at.trim().is_empty() {
        return Err("report.json startedAt must not be empty".to_string());
    }
    Ok(parsed_profile)
}

fn read_and_validate_report(
    out_dir: &Path,
    expected_profile: Option<UiCoverageProfile>,
    repo_ctx: &RepoContext,
    source_fingerprint: &str,
    current_source_fingerprint: &str,
) -> Result<UiCoverageReport, String> {
    let canonical_out_dir =
        fs::canonicalize(out_dir).map_err(|err| format!("UI coverage output directory is missing: {err}"))?;
    let raw = parse_raw_report_file(&canonical_out_dir)?;
    let parsed_profile = validate_raw_report_header(&raw, expected_profile)?;

    let mut validated_routes = Vec::with_capacity(raw.routes.len());
    for route in raw.routes {
        validated_routes.push(validate_route_entry(&canonical_out_dir, route)?);
    }

    Ok(UiCoverageReport {
        version: raw.version,
        engine: raw.engine,
        profile: parsed_profile.as_str().to_string(),
        scope: raw.scope,
        started_at: raw.started_at,
        routes: validated_routes,
        gaps: raw.gaps,
        repo_path: repo_ctx.canonical_path.to_string_lossy().into_owned(),
        repo_name: repo_ctx.repo_name.clone(),
        repo_identity: repo_ctx.repo_identity.clone(),
        source_fingerprint: source_fingerprint.to_string(),
        current_source_fingerprint: current_source_fingerprint.to_string(),
        working_copy_changed: source_fingerprint != current_source_fingerprint,
    })
}

fn write_latest_pointer_atomic(base_dir: &Path, pointer: &LatestCoveragePointer) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(pointer)
        .map_err(|err| format!("Failed to serialize latest coverage pointer: {err}"))?;
    let seq = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let tmp_path = base_dir.join(format!("latest.json.tmp-{}-{seq}", std::process::id()));
    let final_path = base_dir.join("latest.json");

    fs::write(&tmp_path, body).map_err(|err| format!("Failed to write temporary coverage pointer: {err}"))?;
    set_private_file_mode(&tmp_path)?;
    if let Err(err) = fs::rename(&tmp_path, &final_path) {
        if let Err(rm_err) = fs::remove_file(&tmp_path) {
            eprintln!(
                "ui_coverage: failed to clean temp pointer {}: {rm_err}",
                tmp_path.display()
            );
        }
        return Err(format!("Failed to commit latest coverage pointer: {err}"));
    }
    Ok(())
}

pub fn validate_trace_basename(name: &str) -> Result<(), String> {
    if name != EXPECTED_TRACE_BASENAME {
        return Err(format!(
            "Unsafe trace filename `{name}` (expected `{EXPECTED_TRACE_BASENAME}`)"
        ));
    }
    Ok(())
}

fn resolve_trace_file(out_dir: &Path, raw_trace: Option<&str>) -> Result<Option<String>, String> {
    let Some(trace_name) = raw_trace else {
        return Ok(None);
    };
    validate_trace_basename(trace_name)?;
    let candidate = out_dir.join(trace_name);
    let sym_meta = fs::symlink_metadata(&candidate)
        .map_err(|_| format!("Referenced property trace is missing: `{trace_name}`"))?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err(format!("Property trace is not a regular file: `{trace_name}`"));
    }
    if sym_meta.len() == 0 || sym_meta.len() > MAX_TRACE_BYTES {
        return Err(format!("Property trace has invalid size: `{trace_name}`"));
    }
    let Ok(canonical_trace) = fs::canonicalize(&candidate) else {
        return Err(format!("Could not resolve trace path: `{trace_name}`"));
    };
    if canonical_trace.parent() != Some(out_dir) {
        return Err(format!("Property trace escapes private dir: `{trace_name}`"));
    }
    Ok(Some(canonical_trace.to_string_lossy().into_owned()))
}

fn parse_raw_properties_file(out_dir: &Path) -> Result<RawPropertiesReport, String> {
    let report_path = out_dir.join("properties.json");
    let sym_meta = fs::symlink_metadata(&report_path)
        .map_err(|_| "UI property test runner did not produce properties.json".to_string())?;
    if sym_meta.file_type().is_symlink() || !sym_meta.is_file() {
        return Err("properties.json must be a regular file".to_string());
    }
    if sym_meta.len() > MAX_REPORT_BYTES {
        return Err("properties.json exceeds maximum allowed size".to_string());
    }
    let raw_text = fs::read_to_string(&report_path).map_err(|err| format!("Failed to read properties.json: {err}"))?;
    serde_json::from_str(&raw_text).map_err(|err| format!("Invalid properties.json payload: {err}"))
}

fn validate_properties_header(
    raw: &RawPropertiesReport,
    expected_profile: UiCoverageProfile,
) -> Result<UiCoverageProfile, String> {
    if raw.version != EXPECTED_REPORT_VERSION {
        return Err(format!(
            "Unsupported properties.json version {} (expected {EXPECTED_REPORT_VERSION})",
            raw.version
        ));
    }
    if raw.engine != EXPECTED_PROPERTIES_ENGINE {
        return Err(format!(
            "Unsupported property test engine `{}` (expected `{EXPECTED_PROPERTIES_ENGINE}`)",
            raw.engine
        ));
    }
    let parsed_profile = UiCoverageProfile::parse(&raw.profile)?;
    if parsed_profile != expected_profile {
        return Err(format!(
            "Properties profile `{}` does not match requested profile `{}`",
            parsed_profile.as_str(),
            expected_profile.as_str()
        ));
    }
    if raw.scope != EXPECTED_SCOPE {
        return Err(format!(
            "Unsupported properties scope `{}` (expected `{EXPECTED_SCOPE}`)",
            raw.scope
        ));
    }
    Ok(parsed_profile)
}

fn validate_properties_truthfulness(
    status: UiPropertyRunStatus,
    actions: u64,
    properties: &[UiPropertyEntry],
    resolved_trace: Option<&str>,
) -> Result<(), String> {
    for entry in properties {
        if entry.name.trim().is_empty() {
            return Err("properties.json contains a property entry with an empty name".to_string());
        }
    }
    if status == UiPropertyRunStatus::Passed {
        if actions == 0 {
            return Err("properties.json cannot report passed with zero actions".to_string());
        }
        if properties.is_empty() {
            return Err("properties.json cannot report passed without evaluated properties".to_string());
        }
        if properties.iter().any(|entry| entry.status != UiPropertyStatus::Passed) {
            return Err("properties.json cannot report passed when a property did not pass".to_string());
        }
        if resolved_trace.is_none() {
            let msg = "properties.json cannot report passed without trace.bombadil";
            return Err(msg.to_string());
        }
    }
    let has_violation = properties
        .iter()
        .any(|entry| entry.status == UiPropertyStatus::Violated);
    if status == UiPropertyRunStatus::Inconclusive && has_violation {
        let msg = "properties.json cannot report inconclusive with a violation";
        return Err(msg.to_string());
    }
    Ok(())
}

fn read_properties_report(out_dir: &Path, expected_profile: UiCoverageProfile) -> Result<UiPropertiesReport, String> {
    let canonical_out_dir =
        fs::canonicalize(out_dir).map_err(|err| format!("Properties output dir is missing: {err}"))?;
    let raw = parse_raw_properties_file(&canonical_out_dir)?;
    let parsed_profile = validate_properties_header(&raw, expected_profile)?;
    let resolved_trace = resolve_trace_file(&canonical_out_dir, raw.trace.as_deref())?;
    let trace_ref = resolved_trace.as_deref();
    validate_properties_truthfulness(raw.status, raw.actions, &raw.properties, trace_ref)?;

    Ok(UiPropertiesReport {
        version: raw.version,
        engine: raw.engine,
        profile: parsed_profile.as_str().to_string(),
        scope: raw.scope,
        status: raw.status,
        actions: raw.actions,
        properties: raw.properties,
        trace: resolved_trace,
        notes: raw.notes,
    })
}

fn spawn_sanitized_runner(
    config: &RunnerConfig,
    repo_path: &Path,
    paths: &PreparedRunPaths,
    profile: UiCoverageProfile,
    mode: RunnerMode,
) -> Result<Child, String> {
    let trusted_path = build_trusted_path_env(&config.node_bin)?;
    let script_dir = config
        .script_path
        .parent()
        .ok_or_else(|| "Trusted runner script has no parent directory".to_string())?;

    let mut command = Command::new(&config.node_bin);
    command
        .arg(&config.script_path)
        .arg("--repo")
        .arg(repo_path)
        .arg("--out")
        .arg(&paths.out_dir)
        .arg("--profile")
        .arg(profile.as_str());
    if mode == RunnerMode::Properties {
        command.arg("--properties");
    }
    command
        .current_dir(script_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", trusted_path)
        .env("HOME", &paths.isolated_home)
        .env("TMPDIR", &paths.isolated_tmp)
        .env("XDG_CACHE_HOME", &paths.isolated_cache)
        .env("CI", "1")
        .env("NO_COLOR", "1")
        .env("LANG", "C.UTF-8");

    if let Some(browsers_dir) = detect_playwright_browsers_dir() {
        command.env("PLAYWRIGHT_BROWSERS_PATH", browsers_dir);
    }
    if let Some(ui_tools_dir) = &config.ui_tools_dir {
        command.env("ULTRON_UI_TOOLS_DIR", ui_tools_dir);
    }
    if mode == RunnerMode::Properties
        && let Some(bombadil_bin) = &config.bombadil_bin
    {
        command.env("ULTRON_BOMBADIL_BIN", bombadil_bin);
    }

    command
        .spawn()
        .map_err(|err| format!("Failed to start UI coverage runner: {err}"))
}

fn run_ui_coverage_with_config(
    repo: &Path,
    agent_dir: &Path,
    profile: UiCoverageProfile,
    active_runs: &ActiveCoverageRuns,
    config: &RunnerConfig,
) -> Result<UiCoverageReport, String> {
    let repo_ctx = resolve_repo_context(repo)?;
    let _run_guard = active_runs.try_acquire(&repo_ctx.canonical_path)?;
    let source_fingerprint = workbench::workspace_fingerprint(&repo_ctx.canonical_path);
    let paths = prepare_run_paths(agent_dir, &repo_ctx.repo_slug, "runs")?;

    let repo_dir = &repo_ctx.canonical_path;
    let mut child = spawn_sanitized_runner(config, repo_dir, &paths, profile, RunnerMode::Coverage)?;
    wait_for_child(&mut child, config.timeout)?;

    let current_fp = workbench::workspace_fingerprint(&repo_ctx.canonical_path);
    let report = read_and_validate_report(
        &paths.out_dir,
        Some(profile),
        &repo_ctx,
        &source_fingerprint,
        &current_fp,
    )?;

    write_latest_pointer_atomic(
        &paths.base_dir,
        &LatestCoveragePointer {
            version: EXPECTED_REPORT_VERSION,
            run_dir_name: paths.run_dir_name.clone(),
            repo_path: report.repo_path.clone(),
            repo_name: report.repo_name.clone(),
            repo_identity: report.repo_identity.clone(),
            source_fingerprint: report.source_fingerprint.clone(),
        },
    )?;

    Ok(report)
}

fn run_ui_properties_with_config(
    repo: &Path,
    agent_dir: &Path,
    profile: UiCoverageProfile,
    active_runs: &ActiveCoverageRuns,
    config: &RunnerConfig,
) -> Result<UiPropertiesReport, String> {
    let repo_ctx = resolve_repo_context(repo)?;
    let _run_guard = active_runs.try_acquire(&repo_ctx.canonical_path)?;
    let paths = prepare_run_paths(agent_dir, &repo_ctx.repo_slug, "property-runs")?;

    let mut child = spawn_sanitized_runner(
        config,
        &repo_ctx.canonical_path,
        &paths,
        profile,
        RunnerMode::Properties,
    )?;
    let status = wait_for_child_exit(
        &mut child,
        config.timeout,
        "UI property tests timed out before producing properties.json",
    )?;
    if status.success() {
        return read_properties_report(&paths.out_dir, profile);
    }

    let code = format_exit_code(status);
    if !paths.out_dir.join("properties.json").exists() {
        return Err(format!("UI property test runner failed (exit {code})"));
    }
    let report = read_properties_report(&paths.out_dir, profile)
        .map_err(|err| format!("UI property test runner failed (exit {code}): {err}"))?;
    if report.status == UiPropertyRunStatus::Passed {
        return Err(format!(
            "UI property test runner exited with status {code} despite reporting passed"
        ));
    }
    Ok(report)
}

pub fn load_latest_ui_coverage_sync(repo: &Path, agent_dir: &Path) -> Result<Option<UiCoverageReport>, String> {
    let repo_ctx = resolve_repo_context(repo)?;
    let base_dir = repo_coverage_base_dir(agent_dir, &repo_ctx.repo_slug);
    let pointer_path = base_dir.join("latest.json");
    if !pointer_path.exists() {
        return Ok(None);
    }

    let pointer_meta = fs::symlink_metadata(&pointer_path)
        .map_err(|err| format!("Failed to inspect latest coverage pointer: {err}"))?;
    if pointer_meta.file_type().is_symlink() || !pointer_meta.is_file() {
        return Err("Stored latest coverage pointer is not a regular file".to_string());
    }

    let raw_pointer =
        fs::read_to_string(&pointer_path).map_err(|err| format!("Failed to read latest coverage pointer: {err}"))?;
    let pointer: LatestCoveragePointer =
        serde_json::from_str(&raw_pointer).map_err(|err| format!("Invalid latest coverage pointer: {err}"))?;
    if pointer.version != EXPECTED_REPORT_VERSION {
        return Err("Unsupported latest coverage pointer version".to_string());
    }
    validate_safe_run_dir_name(&pointer.run_dir_name)?;

    let runs_dir = fs::canonicalize(base_dir.join("runs"))
        .map_err(|_| "Stored UI coverage runs directory is missing".to_string())?;
    let run_dir = fs::canonicalize(runs_dir.join(&pointer.run_dir_name))
        .map_err(|_| "Stored UI coverage run directory is missing".to_string())?;
    if run_dir.parent() != Some(runs_dir.as_path()) {
        return Err("Stored UI coverage run directory escapes private storage".to_string());
    }

    let current_fp = workbench::workspace_fingerprint(&repo_ctx.canonical_path);
    let report = read_and_validate_report(&run_dir, None, &repo_ctx, &pointer.source_fingerprint, &current_fp)?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestWorkspace {
        root: PathBuf,
    }

    impl TestWorkspace {
        fn new(label: &str) -> Self {
            let seq = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("ultron-ui-cov-{label}-{}-{seq}", std::process::id()));
            fs::create_dir_all(&root).expect("create test workspace");
            Self { root }
        }

        fn path(&self) -> &Path {
            &self.root
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            if let Err(err) = fs::remove_dir_all(&self.root)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                eprintln!("test cleanup failed for {}: {err}", self.root.display());
            }
        }
    }

    fn minimal_png_bytes() -> Vec<u8> {
        let mut bytes = PNG_SIGNATURE.to_vec();
        bytes.extend_from_slice(&[
            0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
        ]);
        bytes
    }

    fn write_stub_runner(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create stub runner parent");
        }
        fs::write(path, body).expect("write stub runner");
    }

    fn stub_config(script_path: PathBuf, timeout: Duration) -> RunnerConfig {
        RunnerConfig {
            node_bin: resolve_trusted_node().expect("node must exist for tests"),
            script_path,
            timeout,
            ui_tools_dir: None,
            bombadil_bin: None,
        }
    }

    #[test]
    fn profile_parser_accepts_only_explicit_profiles() {
        assert_eq!(UiCoverageProfile::parse("openmouth"), Ok(UiCoverageProfile::Openmouth));
        assert_eq!(UiCoverageProfile::parse("generic"), Ok(UiCoverageProfile::Generic));
        for bad in ["", " ", "OpenMouth", "custom", "--flag", "openmouth;id", "../generic"] {
            assert!(UiCoverageProfile::parse(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn trusted_runner_script_points_to_bundled_capture_directory_only() {
        let script = trusted_runner_script();
        let text = script.to_string_lossy();
        assert!(text.ends_with("capture/scenarios/run.mjs"), "unexpected path: {text}");
        assert!(text.starts_with(env!("CARGO_MANIFEST_DIR")));
    }

    #[test]
    fn run_uses_sanitized_env_without_inherited_secrets_and_isolates_per_repo_outputs() {
        let workspace = TestWorkspace::new("env-and-run");
        let repo_a = workspace.path().join("repo-a");
        let repo_b = workspace.path().join("repo-b");
        let agent_dir = workspace.path().join("agent");
        fs::create_dir_all(&repo_a).expect("create repo_a");
        fs::create_dir_all(&repo_b).expect("create repo_b");
        fs::write(repo_a.join("App.tsx"), "export const v = 1;\n").expect("write repo_a file");
        fs::write(repo_b.join("App.tsx"), "export const v = 2;\n").expect("write repo_b file");

        let decoy = repo_a.join("apps/workbench/capture/scenarios/run.mjs");
        write_stub_runner(&decoy, "process.exit(99);\n");

        let env_probe = workspace.path().join("env-probe.json");
        let runner = workspace.path().join("trusted-run.mjs");
        let stub = format!(
            r#"
import fs from "node:fs";
import path from "node:path";

const args = {{}};
for (let idx = 2; idx < process.argv.length; idx += 2) {{
  args[process.argv[idx].replace(/^--/, "")] = process.argv[idx + 1];
}}
const envKeys = Object.keys(process.env).sort();
fs.writeFileSync({probe:?}, JSON.stringify({{
  keys: envKeys,
  path: process.env.PATH || "",
  home: process.env.HOME || "",
  args,
}}));
const png = Buffer.from([0x89,0x50,0x4e,0x47,0x0d,0x0a,0x1a,0x0a,0,0,0,13,73,72,68,82]);
fs.writeFileSync(path.join(args.out, "home.png"), png);
const report = {{
  version: 1,
  engine: "flashwright",
  profile: args.profile,
  scope: "working-copy",
  startedAt: "2026-12-13T00:50:00Z",
  routes: [{{
    path: "/",
    source: "src/App.tsx",
    status: "captured",
    reason: "",
    states: [{{ name: "default", image: "home.png" }}]
  }}],
  gaps: ["Modal confirmation skipped by policy"]
}};
const tmp = path.join(args.out, "report.json.tmp");
fs.writeFileSync(tmp, JSON.stringify(report));
fs.renameSync(tmp, path.join(args.out, "report.json"));
"#,
            probe = env_probe.to_string_lossy()
        );
        write_stub_runner(&runner, &stub);

        let active = ActiveCoverageRuns::default();
        let cfg = stub_config(runner, Duration::from_secs(15));

        let report_a = run_ui_coverage_with_config(&repo_a, &agent_dir, UiCoverageProfile::Openmouth, &active, &cfg)
            .expect("run repo_a succeeds");

        assert_eq!(report_a.version, 1);
        assert_eq!(report_a.engine, "flashwright");
        assert_eq!(report_a.profile, "openmouth");
        assert_eq!(report_a.scope, "working-copy");
        assert_eq!(report_a.repo_name, "repo-a");
        assert!(!report_a.working_copy_changed);
        assert_eq!(report_a.routes.len(), 1);
        let img_path = PathBuf::from(&report_a.routes[0].states[0].image);
        assert!(img_path.is_absolute(), "Rust must resolve image to absolute path");
        assert!(img_path.exists());
        assert_eq!(report_a.gaps, vec!["Modal confirmation skipped by policy"]);

        let probe_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&env_probe).expect("read probe")).expect("parse probe");
        let path_val = probe_json["path"].as_str().expect("PATH string");
        assert!(!path_val.is_empty());
        for entry in std::env::split_paths(path_val) {
            assert!(entry.is_absolute(), "PATH entry must be absolute: {entry:?}");
        }
        let child_home = probe_json["home"].as_str().expect("HOME string");
        let parent_home = std::env::var("HOME").unwrap_or_default();
        assert_ne!(child_home, parent_home, "child HOME must be isolated from host HOME");
        let keys: Vec<&str> = probe_json["keys"]
            .as_array()
            .expect("keys array")
            .iter()
            .filter_map(|val| val.as_str())
            .collect();
        for key in &keys {
            assert!(
                matches!(
                    *key,
                    "PATH"
                        | "HOME"
                        | "TMPDIR"
                        | "XDG_CACHE_HOME"
                        | "CI"
                        | "NO_COLOR"
                        | "LANG"
                        | "PLAYWRIGHT_BROWSERS_PATH"
                        | "ULTRON_UI_TOOLS_DIR"
                ),
                "unexpected inherited env key `{key}`"
            );
        }

        let report_a2 = run_ui_coverage_with_config(&repo_a, &agent_dir, UiCoverageProfile::Generic, &active, &cfg)
            .expect("second run succeeds");
        assert_ne!(
            report_a.routes[0].states[0].image, report_a2.routes[0].states[0].image,
            "each run must write to a unique private output dir"
        );
        assert_eq!(report_a2.profile, "generic");

        assert_eq!(
            load_latest_ui_coverage_sync(&repo_b, &agent_dir).expect("load repo_b latest"),
            None
        );

        fs::write(repo_a.join("Changed.tsx"), "export const extra = true;\n").expect("add file to repo_a");
        let latest_a = load_latest_ui_coverage_sync(&repo_a, &agent_dir)
            .expect("load repo_a latest")
            .expect("latest report exists");
        assert_eq!(latest_a.profile, "generic");
        assert!(latest_a.working_copy_changed);
        assert_ne!(latest_a.source_fingerprint, latest_a.current_source_fingerprint);
    }

    #[test]
    fn rejects_invalid_reports_path_traversal_symlinks_and_non_png_files() {
        let workspace = TestWorkspace::new("validation");
        let repo = workspace.path().join("repo");
        let out = workspace.path().join("out");
        let outside = workspace.path().join("outside.png");
        fs::create_dir_all(&repo).expect("create repo");
        fs::create_dir_all(&out).expect("create out");
        fs::write(&outside, minimal_png_bytes()).expect("write outside png");
        let repo_ctx = resolve_repo_context(&repo).expect("repo ctx");

        fs::write(out.join("ok.png"), minimal_png_bytes()).expect("write ok png");
        let wrong_engine = r#"{"version":1,"engine":"playwright","profile":"openmouth","scope":"working-copy","startedAt":"2026-12-13T00:00:00Z","routes":[],"gaps":[]}"#;
        fs::write(out.join("report.json"), wrong_engine).expect("write report");
        assert!(read_and_validate_report(&out, Some(UiCoverageProfile::Openmouth), &repo_ctx, "a", "a").is_err());

        let traversal = r#"{"version":1,"engine":"flashwright","profile":"openmouth","scope":"working-copy","startedAt":"2026-12-13T00:00:00Z","routes":[{"path":"/","source":"App.tsx","status":"captured","reason":"","states":[{"name":"s","image":"../outside.png"}]}],"gaps":[]}"#;
        fs::write(out.join("report.json"), traversal).expect("write traversal report");
        assert!(read_and_validate_report(&out, Some(UiCoverageProfile::Openmouth), &repo_ctx, "a", "a").is_err());

        fs::write(out.join("fake.png"), b"<html>not a png</html>").expect("write fake png");
        let fake_png = r#"{"version":1,"engine":"flashwright","profile":"openmouth","scope":"working-copy","startedAt":"2026-12-13T00:00:00Z","routes":[{"path":"/","source":"App.tsx","status":"captured","reason":"","states":[{"name":"s","image":"fake.png"}]}],"gaps":[]}"#;
        fs::write(out.join("report.json"), fake_png).expect("write fake png report");
        assert!(read_and_validate_report(&out, Some(UiCoverageProfile::Openmouth), &repo_ctx, "a", "a").is_err());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, out.join("link.png")).expect("create symlink");
            let sym_report = r#"{"version":1,"engine":"flashwright","profile":"openmouth","scope":"working-copy","startedAt":"2026-12-13T00:00:00Z","routes":[{"path":"/","source":"App.tsx","status":"captured","reason":"","states":[{"name":"s","image":"link.png"}]}],"gaps":[]}"#;
            fs::write(out.join("report.json"), sym_report).expect("write symlink report");
            assert!(read_and_validate_report(&out, Some(UiCoverageProfile::Openmouth), &repo_ctx, "a", "a").is_err());
        }
    }

    #[test]
    fn resolves_and_passes_through_ui_tools_dir_only_for_existing_absolute_dirs() {
        let workspace = TestWorkspace::new("ui-tools-dir");
        let tools_dir = workspace.path().join("tools");
        let repo = workspace.path().join("repo");
        let agent_dir = workspace.path().join("agent");
        fs::create_dir_all(&tools_dir).expect("create tools dir");
        fs::create_dir_all(&repo).expect("create repo");
        let file_path = workspace.path().join("not-a-dir");
        fs::write(&file_path, "x").expect("write file");

        assert_eq!(resolve_ui_tools_dir(None), None);
        assert_eq!(resolve_ui_tools_dir(Some(OsStr::new(""))), None);
        assert_eq!(resolve_ui_tools_dir(Some(OsStr::new("relative/tools"))), None);
        assert_eq!(resolve_ui_tools_dir(Some(file_path.as_os_str())), None);
        assert_eq!(
            resolve_ui_tools_dir(Some(tools_dir.as_os_str())),
            Some(tools_dir.clone())
        );

        let env_probe = workspace.path().join("tools-env-probe.json");
        let runner = workspace.path().join("tools-run.mjs");
        let stub = format!(
            r#"
import fs from "node:fs";
import path from "node:path";
const args = {{}};
for (let idx = 2; idx < process.argv.length; idx += 2) {{
  args[process.argv[idx].replace(/^--/, "")] = process.argv[idx + 1];
}}
fs.writeFileSync({probe:?}, JSON.stringify({{
  uiToolsDir: process.env.ULTRON_UI_TOOLS_DIR ?? null,
}}));
fs.writeFileSync(path.join(args.out, "report.json"), JSON.stringify({{
  version: 1,
  engine: "flashwright",
  profile: args.profile,
  scope: "working-copy",
  startedAt: "2026-12-13T01:40:00Z",
  routes: [],
  gaps: []
}}));
"#,
            probe = env_probe.to_string_lossy(),
        );
        write_stub_runner(&runner, &stub);

        let active = ActiveCoverageRuns::default();
        let mut cfg = stub_config(runner, Duration::from_secs(10));
        cfg.ui_tools_dir = Some(tools_dir.clone());
        let report = run_ui_coverage_with_config(&repo, &agent_dir, UiCoverageProfile::Generic, &active, &cfg)
            .expect("run with ULTRON_UI_TOOLS_DIR should succeed");
        assert_eq!(report.profile, "generic");

        let probe_json: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&env_probe).expect("read tools probe"))
                .expect("parse tools probe");
        assert_eq!(
            probe_json["uiToolsDir"].as_str(),
            Some(tools_dir.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn prevents_overlapping_runs_and_releases_lock_after_completion() {
        let workspace = TestWorkspace::new("overlap");
        let repo = workspace.path().join("repo");
        let agent_dir = workspace.path().join("agent");
        fs::create_dir_all(&repo).expect("create repo");
        let marker = workspace.path().join("started");
        let release = workspace.path().join("release");
        let runner = workspace.path().join("gated-run.mjs");
        let stub = format!(
            r#"
import fs from "node:fs";
import path from "node:path";
const args = {{}};
for (let idx = 2; idx < process.argv.length; idx += 2) {{
  args[process.argv[idx].replace(/^--/, "")] = process.argv[idx + 1];
}}
fs.writeFileSync({marker:?}, "running");
const deadline = Date.now() + 8000;
while (!fs.existsSync({release:?}) && Date.now() < deadline) {{
  await new Promise((resolve) => setTimeout(resolve, 15));
}}
fs.writeFileSync(path.join(args.out, "report.json"), JSON.stringify({{
  version: 1,
  engine: "flashwright",
  profile: args.profile,
  scope: "working-copy",
  startedAt: "2026-12-13T00:55:00Z",
  routes: [],
  gaps: []
}}));
"#,
            marker = marker.to_string_lossy(),
            release = release.to_string_lossy()
        );
        write_stub_runner(&runner, &stub);

        let active = Arc::new(ActiveCoverageRuns::default());
        let cfg = stub_config(runner, Duration::from_secs(10));
        let active_bg = Arc::clone(&active);
        let repo_bg = repo.clone();
        let agent_bg = agent_dir.clone();
        let cfg_bg = cfg.clone();

        let handle = std::thread::spawn(move || {
            run_ui_coverage_with_config(&repo_bg, &agent_bg, UiCoverageProfile::Openmouth, &active_bg, &cfg_bg)
        });

        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !marker.exists() && Instant::now() < wait_deadline {
            std::thread::yield_now();
        }
        assert!(marker.exists(), "background runner should have started");

        let overlap = run_ui_coverage_with_config(&repo, &agent_dir, UiCoverageProfile::Generic, &active, &cfg);
        assert!(overlap.is_err(), "overlapping run must be rejected");

        fs::write(&release, "go").expect("release first runner");
        let first = handle.join().expect("join first run");
        assert!(first.is_ok(), "first run should finish cleanly: {first:?}");

        let after_done = run_ui_coverage_with_config(&repo, &agent_dir, UiCoverageProfile::Generic, &active, &cfg);
        assert!(after_done.is_ok(), "subsequent run must succeed after guard drops");
    }

    #[test]
    fn test_resolve_bombadil_bin() {
        let workspace = TestWorkspace::new("bombadil-bin");
        let dir_path = workspace.path().join("bin-dir");
        let non_exec = workspace.path().join("bombadil-non-exec");
        let exec_bin = workspace.path().join("bombadil");
        fs::create_dir_all(&dir_path).expect("create dir");
        fs::write(&non_exec, "#!/bin/sh\nexit 0\n").expect("write non-exec");
        fs::write(&exec_bin, "#!/bin/sh\nexit 0\n").expect("write exec");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_rw = fs::Permissions::from_mode(0o600);
            let mode_rwx = fs::Permissions::from_mode(0o700);
            fs::set_permissions(&non_exec, mode_rw).expect("chmod non-exec");
            fs::set_permissions(&exec_bin, mode_rwx).expect("chmod exec");
        }

        assert_eq!(resolve_bombadil_bin(None), None);
        assert_eq!(resolve_bombadil_bin(Some(OsStr::new(""))), None);
        assert_eq!(resolve_bombadil_bin(Some(OsStr::new("relative/bombadil"))), None);
        assert_eq!(resolve_bombadil_bin(Some(dir_path.as_os_str())), None);
        let missing = workspace.path().join("missing");
        assert_eq!(resolve_bombadil_bin(Some(missing.as_os_str())), None);
        #[cfg(unix)]
        assert_eq!(resolve_bombadil_bin(Some(non_exec.as_os_str())), None);

        let expected = fs::canonicalize(&exec_bin).expect("canonical bombadil");
        assert_eq!(resolve_bombadil_bin(Some(exec_bin.as_os_str())), Some(expected));
    }

    #[test]
    fn test_run_properties_isolated() {
        const ALLOWED_PROP_ENV: &[&str] = &[
            "PATH",
            "HOME",
            "TMPDIR",
            "XDG_CACHE_HOME",
            "CI",
            "NO_COLOR",
            "LANG",
            "PLAYWRIGHT_BROWSERS_PATH",
            "ULTRON_UI_TOOLS_DIR",
            "ULTRON_BOMBADIL_BIN",
        ];

        let workspace = TestWorkspace::new("properties-run");
        let repo = workspace.path().join("repo-prop");
        let agent_dir = workspace.path().join("agent");
        let fake_bombadil = workspace.path().join("bombadil-bin");
        let probe_path = workspace.path().join("prop-probe.json");
        fs::create_dir_all(&repo).expect("create repo");
        fs::write(repo.join("App.tsx"), "export const app = 1;\n").expect("write app");
        fs::write(&fake_bombadil, "#!/bin/sh\nexit 0\n").expect("write fake bombadil");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode_rwx = fs::Permissions::from_mode(0o700);
            fs::set_permissions(&fake_bombadil, mode_rwx).expect("chmod fake bombadil");
        }

        let runner = workspace.path().join("dual-runner.mjs");
        let stub = format!(
            r#"
import fs from "node:fs";
import path from "node:path";

const rawArgs = process.argv.slice(2);
const parsed = {{ flags: [] }};
for (let idx = 0; idx < rawArgs.length; idx += 1) {{
  const tok = rawArgs[idx];
  if (tok === "--properties") {{
    parsed.flags.push(tok);
  }} else if (tok.startsWith("--")) {{
    parsed[tok.slice(2)] = rawArgs[idx + 1];
    idx += 1;
  }}
}}

if (parsed.flags.includes("--properties")) {{
  const envKeys = Object.keys(process.env).sort();
  const childHome = process.env.HOME ?? "";
  const bombadilEnv = process.env.ULTRON_BOMBADIL_BIN ?? null;
  fs.writeFileSync({probe:?}, JSON.stringify({{
    keys: envKeys,
    home: childHome,
    bombadilBin: bombadilEnv,
    parsed,
  }}));
  fs.writeFileSync(path.join(parsed.out, "trace.bombadil"), '{{"action":"click","step":1}}\n');
  const propReport = {{
    version: 1,
    engine: "bombadil",
    profile: parsed.profile,
    scope: "working-copy",
    status: "passed",
    actions: 27,
    properties: [
      {{ name: "no_uncaught_errors", status: "passed", detail: "0 errors across 27 actions" }},
      {{ name: "patient_route_renders", status: "passed", detail: "Clinic views mounted" }},
    ],
    trace: "trace.bombadil",
    notes: ["Completed 30s browser property exploration"],
  }};
  const tmp = path.join(parsed.out, "properties.json.tmp");
  fs.writeFileSync(tmp, JSON.stringify(propReport));
  fs.renameSync(tmp, path.join(parsed.out, "properties.json"));
}} else {{
  const png = Buffer.from([0x89,0x50,0x4e,0x47,0x0d,0x0a,0x1a,0x0a,0,0,0,13,73,72,68,82]);
  fs.writeFileSync(path.join(parsed.out, "home.png"), png);
  const covReport = {{
    version: 1,
    engine: "flashwright",
    profile: parsed.profile,
    scope: "working-copy",
    startedAt: "2026-12-14T01:00:00Z",
    routes: [{{
      path: "/",
      source: "src/App.tsx",
      status: "captured",
      reason: "",
      states: [{{ name: "default", image: "home.png" }}],
    }}],
    gaps: [],
  }};
  fs.writeFileSync(path.join(parsed.out, "report.json"), JSON.stringify(covReport));
}}
"#,
            probe = probe_path.to_string_lossy()
        );
        write_stub_runner(&runner, &stub);

        let active = ActiveCoverageRuns::default();
        let mut cfg = stub_config(runner, Duration::from_secs(15));
        cfg.bombadil_bin = resolve_bombadil_bin(Some(fake_bombadil.as_os_str()));

        let profile = UiCoverageProfile::Openmouth;
        let flashwright_before =
            run_ui_coverage_with_config(&repo, &agent_dir, profile, &active, &cfg).expect("flashwright run succeeds");

        let prop_report =
            run_ui_properties_with_config(&repo, &agent_dir, profile, &active, &cfg).expect("properties run succeeds");

        assert_eq!(prop_report.version, 1);
        assert_eq!(prop_report.engine, "bombadil");
        assert_eq!(prop_report.profile, "openmouth");
        assert_eq!(prop_report.scope, "working-copy");
        assert_eq!(prop_report.status, UiPropertyRunStatus::Passed);
        assert_eq!(prop_report.actions, 27);
        assert_eq!(prop_report.properties.len(), 2);
        assert_eq!(prop_report.notes, vec!["Completed 30s browser property exploration"]);

        let trace_str = prop_report.trace.as_deref().expect("verified absolute trace path");
        let trace_path = PathBuf::from(trace_str);
        assert!(trace_path.is_absolute(), "trace must be absolute: {trace_str}");
        assert!(trace_path.ends_with("trace.bombadil"));
        assert!(trace_path.exists());

        let probe_raw = fs::read_to_string(&probe_path).expect("read probe");
        let probe_json: serde_json::Value = serde_json::from_str(&probe_raw).expect("parse probe");
        let canon_bombadil = fs::canonicalize(&fake_bombadil).expect("canon bombadil");
        assert_eq!(
            probe_json["bombadilBin"].as_str(),
            Some(canon_bombadil.to_string_lossy().as_ref())
        );
        let parent_home = std::env::var("HOME").unwrap_or_default();
        assert_ne!(probe_json["home"].as_str().unwrap_or_default(), parent_home);
        for key in probe_json["keys"]
            .as_array()
            .expect("keys")
            .iter()
            .filter_map(|val| val.as_str())
        {
            assert!(ALLOWED_PROP_ENV.contains(&key), "unexpected env key `{key}`");
        }

        let latest_after = load_latest_ui_coverage_sync(&repo, &agent_dir)
            .expect("load latest flashwright")
            .expect("flashwright report must remain intact");
        assert_eq!(latest_after.engine, "flashwright");
        assert_eq!(latest_after.routes, flashwright_before.routes);
    }

    fn base_properties_json() -> serde_json::Value {
        serde_json::json!({
            "version": 1,
            "engine": "bombadil",
            "profile": "openmouth",
            "scope": "working-copy",
            "status": "passed",
            "actions": 10,
            "properties": [{ "name": "no_errors", "status": "passed", "detail": "ok" }],
            "trace": "trace.bombadil",
            "notes": []
        })
    }

    #[test]
    fn test_validate_properties_report() {
        let workspace = TestWorkspace::new("prop-validation");
        let out = workspace.path().join("out");
        let outside = workspace.path().join("outside.bombadil");
        fs::create_dir_all(&out).expect("create out");
        fs::write(&outside, "{\"step\":1}\n").expect("write outside trace");
        fs::write(out.join("trace.bombadil"), "{\"step\":1}\n").expect("write trace");

        let assert_rejected = |label: &str, payload: serde_json::Value| {
            fs::write(out.join("properties.json"), payload.to_string()).expect("write json");
            assert!(
                read_properties_report(&out, UiCoverageProfile::Openmouth).is_err(),
                "expected invalid case `{label}` to fail"
            );
        };

        let top_level_cases = [
            ("wrong version", "version", serde_json::json!(2)),
            ("wrong engine", "engine", serde_json::json!("flashwright")),
            ("profile mismatch", "profile", serde_json::json!("generic")),
            ("wrong scope", "scope", serde_json::json!("git-head")),
            ("passed zero actions", "actions", serde_json::json!(0)),
            ("passed empty props", "properties", serde_json::json!([])),
            ("passed null trace", "trace", serde_json::json!(null)),
        ];
        for (label, field, value) in top_level_cases {
            let mut payload = base_properties_json();
            payload[field] = value;
            assert_rejected(label, payload);
        }

        let combo_cases = [
            (
                "passed violated prop",
                "passed",
                "violated",
                "no_errors",
                "trace.bombadil",
            ),
            (
                "passed inconclusive prop",
                "passed",
                "inconclusive",
                "no_errors",
                "trace.bombadil",
            ),
            (
                "inconclusive with violation",
                "inconclusive",
                "violated",
                "no_errors",
                "trace.bombadil",
            ),
            ("empty property name", "violated", "violated", "   ", "trace.bombadil"),
            (
                "path traversal trace",
                "violated",
                "violated",
                "no_errors",
                "../outside.bombadil",
            ),
        ];
        for (label, run_status, prop_status, prop_name, trace) in combo_cases {
            let mut payload = base_properties_json();
            payload["status"] = serde_json::json!(run_status);
            payload["trace"] = serde_json::json!(trace);
            payload["properties"][0]["status"] = serde_json::json!(prop_status);
            payload["properties"][0]["name"] = serde_json::json!(prop_name);
            assert_rejected(label, payload);
        }
        fs::write(out.join("trace.bombadil"), b"").expect("write empty trace");
        fs::write(out.join("properties.json"), base_properties_json().to_string()).expect("write passed");
        assert!(
            read_properties_report(&out, UiCoverageProfile::Openmouth).is_err(),
            "empty trace.bombadil must fail validation"
        );

        #[cfg(unix)]
        {
            fs::remove_file(out.join("trace.bombadil")).expect("rm trace");
            std::os::unix::fs::symlink(&outside, out.join("trace.bombadil")).expect("symlink");
            assert!(
                read_properties_report(&out, UiCoverageProfile::Openmouth).is_err(),
                "symlink trace.bombadil must fail validation"
            );
            fs::remove_file(out.join("trace.bombadil")).expect("rm symlink");
        }

        let mut error_payload = base_properties_json();
        error_payload["status"] = serde_json::json!("error");
        error_payload["actions"] = serde_json::json!(0);
        error_payload["properties"] = serde_json::json!([]);
        error_payload["trace"] = serde_json::json!(null);
        error_payload["notes"] = serde_json::json!(["ULTRON_BOMBADIL_BIN missing"]);
        fs::write(out.join("properties.json"), error_payload.to_string()).expect("write error");
        let err_report =
            read_properties_report(&out, UiCoverageProfile::Openmouth).expect("explicit error report should validate");
        assert_eq!(err_report.status, UiPropertyRunStatus::Error);
        assert_eq!(err_report.trace, None);
        assert_eq!(err_report.notes, vec!["ULTRON_BOMBADIL_BIN missing"]);
    }

    #[test]
    fn test_properties_exit_and_lock() {
        let workspace = TestWorkspace::new("prop-exit-lock");
        let repo = workspace.path().join("repo");
        let agent_dir = workspace.path().join("agent");
        fs::create_dir_all(&repo).expect("create repo");
        let generic = UiCoverageProfile::Generic;

        let crash_runner = workspace.path().join("crash.mjs");
        write_stub_runner(&crash_runner, "process.exit(2);\n");
        let active = ActiveCoverageRuns::default();
        let crash_cfg = stub_config(crash_runner, Duration::from_secs(10));
        let crash_res = run_ui_properties_with_config(&repo, &agent_dir, generic, &active, &crash_cfg);
        assert!(crash_res.is_err(), "non-zero exit without properties.json must fail");

        let make_exit_stub = |file_name: &str, status: &str, name: &str, detail: &str, acts: u64| {
            let script = workspace.path().join(file_name);
            let body = format!(
                r#"
import fs from "node:fs";
import path from "node:path";
const outDir = process.argv[process.argv.indexOf("--out") + 1];
const profile = process.argv[process.argv.indexOf("--profile") + 1];
fs.writeFileSync(path.join(outDir, "trace.bombadil"), '{{"step":1}}\n');
fs.writeFileSync(path.join(outDir, "properties.json"), JSON.stringify({{
  version: 1,
  engine: "bombadil",
  profile,
  scope: "working-copy",
  status: {status:?},
  actions: {acts},
  properties: [{{ name: {name:?}, status: {status:?}, detail: {detail:?} }}],
  trace: "trace.bombadil",
  notes: ["Recorded on exit 1"],
}}));
process.exit(1);
"#
            );
            write_stub_runner(&script, &body);
            stub_config(script, Duration::from_secs(10))
        };

        let violated_cfg = make_exit_stub(
            "violated.mjs",
            "violated",
            "no_blank_screen",
            "Root emptied after click #9",
            9,
        );
        let violated_report = run_ui_properties_with_config(&repo, &agent_dir, generic, &active, &violated_cfg)
            .expect("structured violation on non-zero exit should surface report");
        assert_eq!(violated_report.status, UiPropertyRunStatus::Violated);
        assert_eq!(violated_report.actions, 9);
        assert!(
            violated_report
                .trace
                .as_deref()
                .is_some_and(|trace| trace.ends_with("trace.bombadil"))
        );

        let lying_cfg = make_exit_stub("lying.mjs", "passed", "ok", "ok", 5);
        let lying_res = run_ui_properties_with_config(&repo, &agent_dir, generic, &active, &lying_cfg);
        assert!(lying_res.is_err(), "non-zero exit claiming passed must fail");

        let hang_runner = workspace.path().join("hang.mjs");
        write_stub_runner(&hang_runner, "setTimeout(() => {}, 60000);\n");
        let hang_cfg = stub_config(hang_runner, Duration::from_millis(200));
        let hang_res = run_ui_properties_with_config(&repo, &agent_dir, generic, &active, &hang_cfg);
        assert!(hang_res.is_err(), "hung properties runner must time out");

        let guard = active.try_acquire(&repo).expect("acquire shared lock");
        let overlap_res = run_ui_properties_with_config(&repo, &agent_dir, generic, &active, &violated_cfg);
        assert!(overlap_res.is_err(), "overlapping properties run must be blocked");
        drop(guard);
    }

    fn run_fuzz_iteration(active: &ActiveCoverageRuns, candidate: &str, seed: u64, op: usize) {
        if validate_safe_png_basename(candidate).is_ok() {
            assert!(candidate.ends_with(".png"), "seed={seed} op={op} cand={candidate:?}");
            assert!(!candidate.contains('/'));
            assert!(!candidate.contains('\\'));
            assert!(!candidate.contains(".."));
            assert!(!candidate.starts_with('.'));
        }
        if validate_trace_basename(candidate).is_ok() {
            assert_eq!(candidate, EXPECTED_TRACE_BASENAME, "seed={seed} op={op}");
        }

        let slug = sanitize_repo_slug(candidate);
        assert!(!slug.is_empty());
        assert!(!slug.contains('/'));
        assert!(!slug.contains(".."));

        if let Ok(profile) = UiCoverageProfile::parse(candidate) {
            assert!(matches!(
                profile,
                UiCoverageProfile::Openmouth | UiCoverageProfile::Generic
            ));
        }

        if op.is_multiple_of(100) {
            let guard = active.try_acquire(Path::new("/repo")).expect("lock available");
            assert!(active.try_acquire(Path::new("/repo")).is_err());
            drop(guard);
        }
    }

    #[test]
    fn stateful_fuzz_validation_and_run_lock_50_seeds_10k_ops() {
        let alphabet = [
            "a",
            "z",
            "0",
            "_",
            "-",
            ".",
            "..",
            "/",
            "\\",
            ".png",
            "openmouth",
            "generic",
            "\0",
            " ",
        ];
        let active = ActiveCoverageRuns::default();

        for seed in 0..50u64 {
            let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = || {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (rng >> 33) as usize
            };

            for op in 0..10_000usize {
                let len = 1 + (next() % 5);
                let candidate: String = (0..len).map(|_| alphabet[next() % alphabet.len()]).collect();
                run_fuzz_iteration(&active, &candidate, seed, op);
            }
            assert!(
                active.try_acquire(Path::new("/repo")).is_ok(),
                "seed={seed} lock leaked"
            );
        }
    }
}
