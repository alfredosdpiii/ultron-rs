use crate::sources::store::{SourceLedgerStore, SourceStoreError, StagingGuard, copy_dir_checked, extract_tgz_checked};
use roam_core::source::{PluginDiscoveryEntry, SourceKind, redact_auth_in_url};
use serde_json::Value;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::{Duration, timeout};

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;
const DEFAULT_NPM_REGISTRY: &str = "https://registry.npmjs.org";
const MANIFEST_FILE: &str = "plugin.json";
const PACKAGE_FILE: &str = "package.json";
const PLUGIN_ENTRY_FILE: &str = "plugin.mjs";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    Store(SourceStoreError),
    NotFound(String),
    GitFailed(String),
    PinnedRevMismatch { expected: String, actual: String },
    HttpFailed(String),
    RegistryInvalid(String),
    BadManifest(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(e) => write!(f, "{e}"),
            Self::NotFound(msg) => write!(f, "source not found: {msg}"),
            Self::GitFailed(msg) => write!(f, "git resolution failed: {msg}"),
            Self::PinnedRevMismatch { expected, actual } => {
                write!(f, "pinned git rev mismatch: expected {expected}, got {actual}")
            }
            Self::HttpFailed(msg) => write!(f, "registry download failed: {msg}"),
            Self::RegistryInvalid(msg) => write!(f, "invalid registry metadata: {msg}"),
            Self::BadManifest(msg) => write!(f, "bad plugin manifest: {msg}"),
        }
    }
}

impl std::error::Error for ResolveError {}

pub struct ResolvedPayload {
    pub resolved_version: String,
    pub staging: StagingGuard,
    pub plugins: Vec<PluginDiscoveryEntry>,
    pub scripts_ignored: bool,
    pub warnings: Vec<String>,
}

pub async fn resolve_source_into_staging(
    kind: &SourceKind,
    store: &SourceLedgerStore,
) -> Result<ResolvedPayload, ResolveError> {
    match kind {
        SourceKind::Folder { path } => resolve_folder(path, store),
        SourceKind::Git {
            url,
            reference,
            pinned_rev,
        } => resolve_git(url, reference.as_deref(), pinned_rev.as_deref(), store).await,
        SourceKind::Npm {
            package,
            spec,
            registry,
        } => resolve_npm(package, spec.as_deref(), registry.as_deref(), store).await,
    }
}

pub async fn check_remote_version(kind: &SourceKind) -> Result<Option<String>, ResolveError> {
    match kind {
        SourceKind::Folder { path } => {
            if !path.is_dir() {
                return Err(ResolveError::NotFound(path.display().to_string()));
            }
            Ok(read_folder_version(path))
        }
        SourceKind::Git { url, reference, .. } => check_git_remote_rev(url, reference.as_deref()).await,
        SourceKind::Npm {
            package,
            spec,
            registry,
        } => check_npm_remote_version(package, spec.as_deref(), registry.as_deref()).await,
    }
}

fn resolve_folder(path: &Path, store: &SourceLedgerStore) -> Result<ResolvedPayload, ResolveError> {
    if !path.is_dir() {
        return Err(ResolveError::NotFound(path.display().to_string()));
    }
    let staging = store.create_staging_dir("folder").map_err(ResolveError::Store)?;
    copy_dir_checked(path, staging.path()).map_err(ResolveError::Store)?;
    let (plugins, warnings) = discover_plugins_in_dir(staging.path())?;
    let version = read_folder_version(staging.path())
        .or_else(|| plugins.first().map(|p| p.version.clone()))
        .unwrap_or_else(|| "0.0.0-folder".to_owned());
    Ok(ResolvedPayload {
        resolved_version: version,
        staging,
        plugins,
        scripts_ignored: true,
        warnings,
    })
}

async fn resolve_git(
    url: &str,
    reference: Option<&str>,
    pinned_rev: Option<&str>,
    store: &SourceLedgerStore,
) -> Result<ResolvedPayload, ResolveError> {
    let clone_guard = store.create_staging_dir("git-clone").map_err(ResolveError::Store)?;
    let mut clone_cmd = Command::new("git");
    clone_cmd.args(["clone", "--quiet", url]).arg(clone_guard.path());
    run_git(clone_cmd, url).await?;

    if let Some(target_ref) = pinned_rev.or(reference) {
        let mut co = Command::new("git");
        co.arg("-C")
            .arg(clone_guard.path())
            .args(["checkout", "--quiet", target_ref]);
        run_git(co, url).await?;
    }

    let rev = git_rev_parse_head(clone_guard.path(), url).await?;
    if let Some(expected) = pinned_rev
        && !rev.eq_ignore_ascii_case(expected)
    {
        return Err(ResolveError::PinnedRevMismatch {
            expected: expected.to_owned(),
            actual: rev,
        });
    }

    let staging = store.create_staging_dir("git-copy").map_err(ResolveError::Store)?;
    copy_dir_checked(clone_guard.path(), staging.path()).map_err(ResolveError::Store)?;
    let (plugins, warnings) = discover_plugins_in_dir(staging.path())?;
    Ok(ResolvedPayload {
        resolved_version: rev,
        staging,
        plugins,
        scripts_ignored: true,
        warnings,
    })
}

async fn check_git_remote_rev(url: &str, reference: Option<&str>) -> Result<Option<String>, ResolveError> {
    let target = reference.unwrap_or("HEAD");
    let mut cmd = Command::new("git");
    cmd.args(["ls-remote", url, target]);
    let out = run_git(cmd, url).await?;
    let rev = out
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .map(ToOwned::to_owned);
    Ok(rev)
}

async fn git_rev_parse_head(repo_dir: &Path, url: &str) -> Result<String, ResolveError> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo_dir).args(["rev-parse", "HEAD"]);
    let out = run_git(cmd, url).await?;
    Ok(out.trim().to_owned())
}

async fn run_git(mut cmd: Command, url: &str) -> Result<String, ResolveError> {
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    let output = cmd
        .output()
        .await
        .map_err(|e| ResolveError::GitFailed(redact_auth_in_url(&e.to_string())))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let safe_url = redact_auth_in_url(url);
    let safe_err = redact_auth_in_url(stderr.trim());
    Err(ResolveError::GitFailed(format!("{safe_url}: {safe_err}")))
}

async fn resolve_npm(
    package: &str,
    spec: Option<&str>,
    registry: Option<&str>,
    store: &SourceLedgerStore,
) -> Result<ResolvedPayload, ResolveError> {
    let (resolved_version, tgz_bytes) = fetch_npm_tarball(package, spec, registry).await?;
    let staging = store.create_staging_dir("npm").map_err(ResolveError::Store)?;
    extract_tgz_checked(&tgz_bytes, staging.path()).map_err(ResolveError::Store)?;
    let (plugins, mut warnings) = discover_plugins_in_dir(staging.path())?;
    if has_npm_lifecycle_scripts(staging.path()) {
        warnings.push("npm lifecycle scripts were ignored (--ignore-scripts policy)".to_owned());
    }
    Ok(ResolvedPayload {
        resolved_version,
        staging,
        plugins,
        scripts_ignored: true,
        warnings,
    })
}

async fn check_npm_remote_version(
    package: &str,
    spec: Option<&str>,
    registry: Option<&str>,
) -> Result<Option<String>, ResolveError> {
    let reg_base = registry.unwrap_or(DEFAULT_NPM_REGISTRY).trim_end_matches('/');
    if !reg_base.starts_with("http://") {
        return Ok(None);
    }
    let meta = fetch_registry_metadata(reg_base, package).await?;
    let (ver, _) = select_registry_version(&meta, spec)?;
    Ok(Some(ver))
}

async fn fetch_npm_tarball(
    package: &str,
    spec: Option<&str>,
    registry: Option<&str>,
) -> Result<(String, Vec<u8>), ResolveError> {
    if package.ends_with(".tgz") && Path::new(package).is_file() {
        let bytes = fs::read(package).map_err(|e| ResolveError::HttpFailed(e.to_string()))?;
        return Ok((spec.unwrap_or("local-tarball").to_owned(), bytes));
    }
    let reg_base = registry.unwrap_or(DEFAULT_NPM_REGISTRY).trim_end_matches('/');
    let meta = fetch_registry_metadata(reg_base, package).await?;
    let (ver, tarball_url) = select_registry_version(&meta, spec)?;
    let tgz_bytes = http_get_bytes(&tarball_url).await?;
    Ok((ver, tgz_bytes))
}

async fn fetch_registry_metadata(reg_base: &str, package: &str) -> Result<Value, ResolveError> {
    let encoded = package.replace('/', "%2f");
    let url = format!("{reg_base}/{encoded}");
    let bytes = http_get_bytes(&url).await?;
    serde_json::from_slice(&bytes).map_err(|e| ResolveError::RegistryInvalid(e.to_string()))
}

fn select_registry_version(meta: &Value, spec: Option<&str>) -> Result<(String, String), ResolveError> {
    let wanted = match spec {
        Some(s) if s != "latest" => s.to_owned(),
        _ => meta
            .get("dist-tags")
            .and_then(|t| t.get("latest"))
            .and_then(Value::as_str)
            .ok_or_else(|| ResolveError::RegistryInvalid("missing dist-tags.latest".to_owned()))?
            .to_owned(),
    };
    let tarball = meta
        .get("versions")
        .and_then(|v| v.get(&wanted))
        .and_then(|v| v.get("dist"))
        .and_then(|d| d.get("tarball"))
        .and_then(Value::as_str)
        .ok_or_else(|| ResolveError::RegistryInvalid(format!("missing tarball URL for version {wanted}")))?;
    Ok((wanted, tarball.to_owned()))
}

async fn http_get_bytes(url: &str) -> Result<Vec<u8>, ResolveError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| ResolveError::HttpFailed(format!("unsupported scheme in {}", redact_auth_in_url(url))))?;
    let (authority, path_part) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let path = format!("/{path_part}");

    let fut = async {
        let mut stream = TcpStream::connect(host_port).await.map_err(|e| e.to_string())?;
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        stream
            .take(MAX_HTTP_BODY_BYTES as u64)
            .read_to_end(&mut buf)
            .await
            .map_err(|e| e.to_string())?;
        parse_http_response(&buf)
    };

    timeout(HTTP_TIMEOUT, fut)
        .await
        .map_err(|_| ResolveError::HttpFailed(format!("timeout fetching {}", redact_auth_in_url(url))))?
        .map_err(|e| ResolveError::HttpFailed(format!("{}: {e}", redact_auth_in_url(url))))
}

fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>, String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response".to_owned())?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status_code: u16 = head
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP {status_code}"));
    }
    let body = &raw[split + 4..];
    let is_chunked = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked")
    });
    if is_chunked {
        decode_chunked_body(body)
    } else {
        Ok(body.to_vec())
    }
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            return Err("truncated chunk header".to_owned());
        };
        let size_str = String::from_utf8_lossy(&data[..pos]);
        let size = usize::from_str_radix(size_str.trim(), 16).map_err(|e| e.to_string())?;
        data = &data[pos + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size + 2 {
            return Err("truncated chunk payload".to_owned());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

fn has_npm_lifecycle_scripts(root: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(root.join(PACKAGE_FILE)) else {
        return false;
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(scripts) = val.get("scripts").and_then(Value::as_object) else {
        return false;
    };
    ["preinstall", "install", "postinstall", "prepare"]
        .iter()
        .any(|k| scripts.contains_key(*k))
}

fn read_folder_version(root: &Path) -> Option<String> {
    let pkg = fs::read_to_string(root.join(PACKAGE_FILE)).ok()?;
    let val: Value = serde_json::from_str(&pkg).ok()?;
    val.get("version").and_then(Value::as_str).map(ToOwned::to_owned)
}

/// Discovers single-plugin (`plugin.json` at root) or multi-plugin (`plugins/*/plugin.json` or `*/plugin.json`) layouts.
pub fn discover_plugins_in_dir(root: &Path) -> Result<(Vec<PluginDiscoveryEntry>, Vec<String>), ResolveError> {
    let manifest_dirs = collect_plugin_dirs(root);
    if manifest_dirs.is_empty() {
        return Err(ResolveError::BadManifest(
            "no plugin.json found in source root or plugin subdirectories".to_owned(),
        ));
    }

    let mut plugins = Vec::with_capacity(manifest_dirs.len());
    let mut warnings = Vec::new();
    for dir in manifest_dirs {
        let rel = dir
            .strip_prefix(root)
            .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
        let (entry, mut dir_warnings) = parse_plugin_dir(&dir, rel)?;
        plugins.push(entry);
        warnings.append(&mut dir_warnings);
    }
    plugins.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.relative_path.cmp(&b.relative_path)));
    Ok((plugins, warnings))
}

fn collect_plugin_dirs(root: &Path) -> Vec<PathBuf> {
    if root.join(MANIFEST_FILE).is_file() {
        return vec![root.to_path_buf()];
    }
    let mut dirs = Vec::new();
    let plugins_sub = root.join("plugins");
    let scan_root = if plugins_sub.is_dir() {
        plugins_sub
    } else {
        root.to_path_buf()
    };
    if let Ok(entries) = fs::read_dir(&scan_root) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() && p.join(MANIFEST_FILE).is_file() {
                dirs.push(p);
            }
        }
    }
    dirs.sort();
    dirs
}

fn parse_plugin_dir(dir: &Path, relative_path: String) -> Result<(PluginDiscoveryEntry, Vec<String>), ResolveError> {
    let raw = fs::read_to_string(dir.join(MANIFEST_FILE))
        .map_err(|e| ResolveError::BadManifest(format!("cannot read manifest: {e}")))?;
    let val: Value = serde_json::from_str(&raw).map_err(|e| ResolveError::BadManifest(format!("invalid JSON: {e}")))?;

    let name = val
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ResolveError::BadManifest("missing `name` in manifest".to_owned()))?
        .to_owned();

    if let Ok(code) = fs::read_to_string(dir.join(PLUGIN_ENTRY_FILE))
        && code.contains("export async function register")
    {
        return Err(ResolveError::BadManifest(format!(
            "plugin `{name}` exports async register(api); must be synchronous"
        )));
    }

    let mut warnings = Vec::new();
    if has_npm_lifecycle_scripts(dir) {
        warnings.push(format!("plugin `{name}` declares lifecycle scripts (ignored)"));
    }

    let entry = PluginDiscoveryEntry {
        name,
        version: val.get("version").and_then(Value::as_str).unwrap_or("0.1.0").to_owned(),
        api_version: val
            .get("apiVersion")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(1),
        title: val.get("title").and_then(Value::as_str).unwrap_or("").to_owned(),
        description: val.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
        relative_path,
        requires: extract_string_array(&val, "requires"),
        optional_requires: extract_string_array(&val, "optionalRequires"),
        always_on: val.get("alwaysOn").and_then(Value::as_bool).unwrap_or(false),
        base_required: val.get("baseRequired").and_then(Value::as_bool).unwrap_or(false),
        default_enabled: val.get("default").and_then(Value::as_str) != Some("off"),
        permissions: extract_string_array(&val, "permissions"),
    };
    Ok((entry, warnings))
}

fn extract_string_array(val: &Value, key: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .map_or_default(|arr| arr.iter().filter_map(Value::as_str).map(ToOwned::to_owned).collect())
}
