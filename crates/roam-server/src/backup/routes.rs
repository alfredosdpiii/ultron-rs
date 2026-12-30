//! Authenticated HTTP routes (`/_pi-roam/backup/*`, mirrored under `/_p4/backup/*`)
//! and local control socket command dispatch (`backup.*`).

use crate::backup::{
    BackupError, BackupRunOptions, BackupService, BackupTargetSpec, StagedRestoreOptions, execute_staged_restore,
    preview_restore_conflicts,
};
use crate::http::router::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteConflictError, RouteHandler};
use crate::identity::{IdentityStore, wall_now_ms};
use crate::local::LocalAnswer;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use roam_data::snapshot_reader::{MANIFEST_FILENAME, PAYLOAD_DIRNAME, SnapshotArchiveReader};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

pub const BACKUP_STATUS_PATH: &str = "/_pi-roam/backup/status";
pub const BACKUP_TARGETS_PATH: &str = "/_pi-roam/backup/targets";
pub const BACKUP_RUN_PATH: &str = "/_pi-roam/backup/run";
pub const BACKUP_DEVICES_PATH: &str = "/_pi-roam/backup/devices";
pub const BACKUP_DEVICES_DOWNLOAD_PATH: &str = "/_pi-roam/backup/devices/download";
pub const BACKUP_RESTORE_PREVIEW_PATH: &str = "/_pi-roam/backup/restore/preview";
pub const BACKUP_RESTORE_APPLY_PATH: &str = "/_pi-roam/backup/restore/apply";

type BackupRouteFn = fn(&Arc<BackupService>, &AdmittedHttpRequest) -> Result<Value, BackupError>;

const ROUTE_TABLE: &[(&str, &str, BackupRouteFn)] = &[
    ("GET", BACKUP_STATUS_PATH, http_status),
    ("GET", BACKUP_TARGETS_PATH, http_list_targets),
    ("POST", BACKUP_TARGETS_PATH, http_register_target),
    ("POST", BACKUP_RUN_PATH, http_run_backup),
    ("GET", BACKUP_DEVICES_PATH, http_list_devices),
    ("GET", BACKUP_DEVICES_DOWNLOAD_PATH, http_download_device),
    ("POST", BACKUP_RESTORE_PREVIEW_PATH, http_restore_preview),
    ("POST", BACKUP_RESTORE_APPLY_PATH, http_restore_apply),
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunBackupBody {
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    encryption_key_fingerprint: Option<String>,
    #[serde(default)]
    max_total_bytes: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestorePreviewBody {
    device_id: String,
    destination_dir: PathBuf,
    #[serde(default)]
    carry_over_hooks: Vec<String>,
    #[serde(default)]
    expected_key_fingerprint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RestoreApplyBody {
    device_id: String,
    destination_dir: PathBuf,
    #[serde(default)]
    carry_over_hooks: Vec<String>,
    #[serde(default)]
    expected_key_fingerprint: Option<String>,
    #[serde(default)]
    max_total_bytes: Option<u64>,
}

pub fn register_backup_routes(
    router: &HttpRouter,
    identity: Arc<IdentityStore>,
    service: Arc<BackupService>,
) -> Result<(), RouteConflictError> {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler) in ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| with_auth(&id, req, |r| handler(&svc, r))),
        );
    }
    router.register_base_routes("pi.backup", routes)
}

fn with_auth<F>(identity: &IdentityStore, req: &AdmittedHttpRequest, handler: F) -> RoamHttpResponse
where
    F: FnOnce(&AdmittedHttpRequest) -> Result<Value, BackupError>,
{
    let bearer = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, v)| v.strip_prefix("Bearer ").or_else(|| v.strip_prefix("bearer ")));
    let Some(token) = bearer else {
        return json_error(401, "unauthorized", "missing Bearer token");
    };
    if identity.authenticate_bearer(token.trim(), None, wall_now_ms()).is_err() {
        return json_error(401, "unauthorized", "invalid or expired Bearer token");
    }
    match handler(req) {
        Ok(value) => RoamHttpResponse::ok_json(&value)
            .with_header("Cache-Control", "no-store")
            .with_header("Referrer-Policy", "no-referrer"),
        Err(err) => json_error(error_status(&err), err.code_str(), &err.to_string()),
    }
}

fn error_status(err: &BackupError) -> u16 {
    match err {
        BackupError::Unauthorized(_) => 401,
        BackupError::DeviceNotFound(_) | BackupError::TargetNotFound(_) => 404,
        BackupError::InstanceLocked { .. } => 409,
        BackupError::BadRequest(_) | BackupError::InvalidTarget(_) | BackupError::UnknownCarryOverHook(_) => 400,
        BackupError::Snapshot(_) => 422,
        _ => 500,
    }
}

fn json_error(status: u16, code: &str, message: &str) -> RoamHttpResponse {
    let body = serde_json::to_vec(&json!({ "ok": false, "error": { "code": code, "message": message } }))
        .unwrap_or_else(|_| br#"{"ok":false}"#.to_vec());
    RoamHttpResponse::new(status, body)
        .with_header("Content-Type", "application/json; charset=utf-8")
        .with_header("Cache-Control", "no-store")
        .with_header("Referrer-Policy", "no-referrer")
}

fn parse_json_body<T: serde::de::DeserializeOwned>(req: &AdmittedHttpRequest) -> Result<T, BackupError> {
    serde_json::from_slice(&req.body).map_err(|err| BackupError::BadRequest(err.to_string()))
}

fn query_param<'a>(query: Option<&'a str>, key: &str) -> Option<&'a str> {
    for pair in query?.split('&') {
        let (k, v) = pair.split_once('=')?;
        if k == key {
            return Some(v);
        }
    }
    None
}

fn http_status(svc: &Arc<BackupService>, _req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    Ok(svc.status_payload())
}

fn http_list_targets(svc: &Arc<BackupService>, _req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    Ok(json!({ "ok": true, "targets": svc.list_targets() }))
}

fn http_register_target(svc: &Arc<BackupService>, req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let spec: BackupTargetSpec = parse_json_body(req)?;
    svc.register_target(spec)?;
    Ok(json!({ "ok": true, "targets": svc.list_targets() }))
}

fn http_run_backup(svc: &Arc<BackupService>, req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let body: RunBackupBody = if req.body.is_empty() {
        RunBackupBody {
            device_id: None,
            encryption_key_fingerprint: None,
            max_total_bytes: None,
        }
    } else {
        parse_json_body(req)?
    };
    let opts = BackupRunOptions {
        device_id: body.device_id.unwrap_or_default(),
        created_at_ms: wall_now_ms(),
        encryption_key_fingerprint: body.encryption_key_fingerprint,
        max_total_bytes: body.max_total_bytes,
        ..BackupRunOptions::default()
    };
    let result = svc.run_backup(&opts)?;
    Ok(json!({ "ok": true, "result": result }))
}

fn http_list_devices(svc: &Arc<BackupService>, _req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let devices = svc.list_device_backups()?;
    Ok(json!({ "ok": true, "devices": devices }))
}

fn encode_archive_files(
    archive_dir: &std::path::Path,
    reader: &SnapshotArchiveReader,
) -> Result<BTreeMap<String, String>, BackupError> {
    let mut files = BTreeMap::new();
    for entry in &reader.manifest().targets {
        let full = archive_dir.join(PAYLOAD_DIRNAME).join(&entry.relative_path);
        let bytes = fs::read(&full).map_err(|err| BackupError::Io {
            path: full,
            message: err.to_string(),
        })?;
        files.insert(entry.relative_path.clone(), BASE64_STANDARD.encode(bytes));
    }
    Ok(files)
}

pub fn serialize_archive_bundle_json(archive_dir: &std::path::Path, device_id: &str) -> Result<Value, BackupError> {
    let reader = SnapshotArchiveReader::open(archive_dir, None)?;
    let manifest_path = archive_dir.join(MANIFEST_FILENAME);
    let manifest_raw = fs::read_to_string(&manifest_path).map_err(|err| BackupError::Io {
        path: manifest_path,
        message: err.to_string(),
    })?;
    let files = encode_archive_files(archive_dir, &reader)?;
    Ok(json!({
        "ok": true,
        "deviceId": device_id,
        "manifestJson": manifest_raw,
        "filesBase64": files,
    }))
}

fn http_download_device(svc: &Arc<BackupService>, req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let device_id = query_param(req.query.as_deref(), "device")
        .ok_or_else(|| BackupError::BadRequest("missing ?device=<id> query parameter".to_owned()))?;
    let archive_dir = svc.archive_dir_for_device(device_id)?;
    serialize_archive_bundle_json(&archive_dir, device_id)
}

fn http_restore_preview(svc: &Arc<BackupService>, req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let body: RestorePreviewBody = parse_json_body(req)?;
    let archive_dir = svc.archive_dir_for_device(&body.device_id)?;
    let preview = preview_restore_conflicts(
        &archive_dir,
        &body.destination_dir,
        &body.carry_over_hooks,
        body.expected_key_fingerprint.as_deref(),
    )?;
    Ok(json!({ "ok": true, "preview": preview }))
}

fn http_restore_apply(svc: &Arc<BackupService>, req: &AdmittedHttpRequest) -> Result<Value, BackupError> {
    let body: RestoreApplyBody = parse_json_body(req)?;
    let archive_dir = svc.archive_dir_for_device(&body.device_id)?;
    let report = execute_staged_restore(
        &archive_dir,
        &body.destination_dir,
        &StagedRestoreOptions {
            expected_key_fingerprint: body.expected_key_fingerprint,
            carry_over_hooks: body.carry_over_hooks,
            max_total_bytes: body.max_total_bytes,
            now_ms: wall_now_ms(),
            simulate_swap_failure: false,
        },
    )?;
    Ok(json!({ "ok": true, "report": report }))
}

pub fn dispatch_backup_local_command(service: &Arc<BackupService>, name: &str, args: Option<&Value>) -> LocalAnswer {
    let result: Result<Value, BackupError> = match name {
        "backup.status" => Ok(service.status_payload()),
        "backup.targets" => Ok(json!({ "targets": service.list_targets() })),
        "backup.devices" => service
            .list_device_backups()
            .map(|devices| json!({ "devices": devices })),
        "backup.run" => {
            let device_id = args
                .and_then(|v| v.get("deviceId"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let opts = BackupRunOptions {
                device_id,
                created_at_ms: wall_now_ms(),
                ..BackupRunOptions::default()
            };
            service.run_backup(&opts).map(|r| json!(r))
        }
        other => Err(BackupError::BadRequest(format!("unknown backup command: {other}"))),
    };
    match result {
        Ok(value) => LocalAnswer::Answer { value },
        Err(err) => LocalAnswer::Error {
            code: err.code_str().to_owned(),
            message: err.to_string(),
        },
    }
}
