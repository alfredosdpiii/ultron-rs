//! Minimal HTTP/1.1 client for listing and downloading device backups from a Radius twin.

use crate::backup::routes::{BACKUP_DEVICES_DOWNLOAD_PATH, BACKUP_DEVICES_PATH};
use crate::backup::types::{BackupError, DeviceBackupSummary};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use roam_data::snapshot_reader::{MANIFEST_FILENAME, PAYLOAD_DIRNAME, validate_relative_path};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DevicesListResponse {
    devices: Vec<DeviceBackupSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadBundleResponse {
    manifest_json: String,
    files_base64: BTreeMap<String, String>,
}

fn io_err(path: &Path, err: std::io::Error) -> BackupError {
    BackupError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn parse_http_host_port(base_url: &str) -> Result<(String, String), BackupError> {
    let stripped = base_url
        .trim()
        .strip_prefix("http://")
        .ok_or_else(|| BackupError::BadRequest(format!("radius-url must start with http://, got {base_url}")))?;
    let (host_port, base_path) = match stripped.split_once('/') {
        Some((hp, rest)) => (hp.to_owned(), format!("/{}", rest.trim_end_matches('/'))),
        None => (stripped.to_owned(), String::new()),
    };
    if host_port.is_empty() {
        return Err(BackupError::BadRequest("empty host in radius-url".to_owned()));
    }
    let addr = if host_port.contains(':') {
        host_port
    } else {
        format!("{host_port}:80")
    };
    Ok((addr, base_path))
}

fn format_get_request(addr: &str, base_path: &str, path_and_query: &str, bearer_token: Option<&str>) -> String {
    let target = if base_path.is_empty() || base_path == "/" {
        path_and_query.to_owned()
    } else {
        format!("{base_path}{path_and_query}")
    };
    let auth = bearer_token.map_or_default(|tok| format!("Authorization: Bearer {tok}\r\n"));
    format!("GET {target} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{auth}\r\n")
}

fn http_get_json_bytes(
    base_url: &str,
    path_and_query: &str,
    bearer_token: Option<&str>,
) -> Result<Vec<u8>, BackupError> {
    let (addr, base_path) = parse_http_host_port(base_url)?;
    let req = format_get_request(&addr, &base_path, path_and_query, bearer_token);
    let mut stream = TcpStream::connect(&addr).map_err(|e| io_err(Path::new(&addr), e))?;
    // Socket timeout hints are best-effort; reads still fail on peer drop.
    let _ = stream.set_read_timeout(Some(HTTP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_TIMEOUT));
    stream
        .write_all(req.as_bytes())
        .map_err(|e| io_err(Path::new(&addr), e))?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| io_err(Path::new(&addr), e))?;
    extract_http_body(&raw)
}

fn extract_http_body(raw: &[u8]) -> Result<Vec<u8>, BackupError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| BackupError::BadRequest("malformed HTTP response from radius twin".to_owned()))?;
    let header_str = std::str::from_utf8(&raw[..sep])
        .map_err(|_| BackupError::BadRequest("non-UTF-8 HTTP headers from radius twin".to_owned()))?;
    let status_code: u16 = header_str
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = &raw[sep + 4..];
    if !(200..300).contains(&status_code) {
        return Err(BackupError::BadRequest(format!(
            "radius twin returned HTTP {status_code}: {}",
            String::from_utf8_lossy(body)
        )));
    }
    Ok(body.to_vec())
}

pub fn list_radius_device_backups(
    base_url: &str,
    bearer_token: Option<&str>,
) -> Result<Vec<DeviceBackupSummary>, BackupError> {
    let body = http_get_json_bytes(base_url, BACKUP_DEVICES_PATH, bearer_token)?;
    let parsed: DevicesListResponse = serde_json::from_slice(&body)
        .map_err(|err| BackupError::BadRequest(format!("invalid devices JSON from radius twin: {err}")))?;
    Ok(parsed.devices)
}

fn write_decoded_bundle_file(payload_dir: &Path, rel_str: &str, b64: &str) -> Result<(), BackupError> {
    let rel = validate_relative_path(rel_str)?;
    let decoded = BASE64_STANDARD
        .decode(b64.as_bytes())
        .map_err(|err| BackupError::BadRequest(format!("invalid base64 for {rel_str}: {err}")))?;
    let full = payload_dir.join(&rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    fs::write(&full, decoded).map_err(|e| io_err(&full, e))
}

pub fn download_radius_device_bundle(
    base_url: &str,
    device_id: &str,
    bearer_token: Option<&str>,
    target_dir: &Path,
) -> Result<PathBuf, BackupError> {
    let path_q = format!("{BACKUP_DEVICES_DOWNLOAD_PATH}?device={device_id}");
    let body = http_get_json_bytes(base_url, &path_q, bearer_token)?;
    let bundle: DownloadBundleResponse = serde_json::from_slice(&body)
        .map_err(|err| BackupError::BadRequest(format!("invalid bundle JSON from radius twin: {err}")))?;

    let payload_dir = target_dir.join(PAYLOAD_DIRNAME);
    fs::create_dir_all(&payload_dir).map_err(|e| io_err(&payload_dir, e))?;
    let manifest_path = target_dir.join(MANIFEST_FILENAME);
    fs::write(&manifest_path, bundle.manifest_json.as_bytes()).map_err(|e| io_err(&manifest_path, e))?;

    for (rel_str, b64) in &bundle.files_base64 {
        write_decoded_bundle_file(&payload_dir, rel_str, b64)?;
    }
    Ok(target_dir.to_path_buf())
}
