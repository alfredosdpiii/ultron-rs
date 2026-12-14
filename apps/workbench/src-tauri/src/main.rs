#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ael_host;
mod review_cmds;
mod ui_coverage;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use tauri::Manager as _;
use tauri::ipc::Channel;
use workbench::ael::AelFileContract;
use workbench::model::{GraphPatch, OverlayEntry, RevisionDiff, WorkbenchSnapshot};
use workbench::projections::{ProjectionComparison, ProjectionKind};

const DEFAULT_DESKTOP_ZOOM: f64 = 1.4;
const MIN_DESKTOP_ZOOM: f64 = 0.8;
const MAX_DESKTOP_ZOOM: f64 = 2.2;

fn resolve_initial_zoom(raw: Option<&str>) -> f64 {
    match raw.and_then(|value| value.trim().parse::<f64>().ok()) {
        Some(zoom) if zoom.is_finite() => zoom.clamp(MIN_DESKTOP_ZOOM, MAX_DESKTOP_ZOOM),
        _ => DEFAULT_DESKTOP_ZOOM,
    }
}

pub(crate) struct AppState {
    pub(crate) default_repo: PathBuf,
    pub(crate) agent_dir: PathBuf,
    watch_generation: Mutex<u64>,
    initial_zoom: f64,
    pub(crate) ael_host: Arc<ael_host::AelHostManager>,
    pub(crate) ui_coverage_runs: Arc<ui_coverage::ActiveCoverageRuns>,
}

#[tauri::command]
fn get_initial_zoom(state: tauri::State<'_, AppState>) -> f64 {
    state.initial_zoom
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|err| format!("background task failed: {err}"))?
}

fn read_source_file_sync(repo: &Path, rel_path: &str) -> Result<String, String> {
    let target = repo.join(rel_path);
    std::fs::read_to_string(&target).map_err(|err| format!("{}: {err}", target.display()))
}

fn read_asset_data_url_sync(asset_path: &str) -> Result<String, String> {
    let path = PathBuf::from(asset_path);
    let bytes = std::fs::read(&path).map_err(|err| format!("{}: {err}", path.display()))?;
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        _ => "image/png",
    };
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

fn trigger_capture_sync(repo: &Path, agent_dir: &Path) -> Result<Vec<OverlayEntry>, String> {
    let candidate_in_repo = repo.join("apps/workbench/capture/flashwright-capture.mjs");
    let bundled_script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../capture/flashwright-capture.mjs");
    let script_opt = if candidate_in_repo.exists() {
        Some(candidate_in_repo)
    } else if bundled_script.exists() {
        Some(bundled_script)
    } else {
        None
    };
    workbench::capture_overlays(repo, agent_dir, script_opt.as_deref()).map_err(|err| err.to_string())
}

#[tauri::command]
fn get_default_repo(state: tauri::State<'_, AppState>) -> String {
    state.default_repo.to_string_lossy().into_owned()
}

#[tauri::command]
async fn load_snapshot(
    repo_path: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<WorkbenchSnapshot, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || {
        workbench::scan_repo_with_options(
            &repo,
            &agent_dir,
            workbench::ScanOptions {
                write_spec_if_missing: true,
                auto_init_ael: true,
                accept_spec_changes: false,
            },
        )
        .map_err(|err| err.to_string())
    })
    .await
}

#[tauri::command]
async fn load_revision_diff(
    repo_path: Option<String>,
    base_rev: String,
    head_rev: String,
    state: tauri::State<'_, AppState>,
) -> Result<RevisionDiff, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || {
        workbench::diff_revisions(&repo, &agent_dir, &base_rev, &head_rev).map_err(|err| err.to_string())
    })
    .await
}

#[tauri::command]
async fn draft_ael_spec(
    repo_path: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<WorkbenchSnapshot, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || workbench::draft_and_save_ael(&repo, &agent_dir).map_err(|err| err.to_string())).await
}

#[tauri::command]
async fn run_ael_check(
    repo_path: Option<String>,
    accept_spec_changes: Option<bool>,
    state: tauri::State<'_, AppState>,
) -> Result<WorkbenchSnapshot, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    let accept = accept_spec_changes.unwrap_or(false);
    run_blocking(move || workbench::run_ael_check(&repo, &agent_dir, accept).map_err(|err| err.to_string())).await
}

#[tauri::command]
async fn run_ael_lock(
    repo_path: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<WorkbenchSnapshot, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || workbench::run_ael_lock(&repo, &agent_dir).map_err(|err| err.to_string())).await
}

#[tauri::command]
async fn get_ael_file_contract(
    repo_path: Option<String>,
    rel_path: String,
    state: tauri::State<'_, AppState>,
) -> Result<AelFileContract, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    run_blocking(move || Ok(workbench::get_ael_file_contract(&repo, &rel_path))).await
}

#[tauri::command]
async fn load_projection_comparison(
    repo_path: Option<String>,
    base_rev: String,
    head_rev: String,
    kind: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ProjectionComparison>, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || {
        if let Some(raw_kind) = kind {
            let parsed = ProjectionKind::from_str_opt(&raw_kind)
                .ok_or_else(|| format!("unknown projection kind `{raw_kind}`"))?;
            let single = workbench::compare_projection(&repo, &agent_dir, &base_rev, &head_rev, parsed)
                .map_err(|err| err.to_string())?;
            return Ok(vec![single]);
        }
        let delta =
            workbench::diff_revisions(&repo, &agent_dir, &base_rev, &head_rev).map_err(|err| err.to_string())?;
        Ok(delta.projections)
    })
    .await
}

#[tauri::command]
async fn pin_boundary(
    repo_path: Option<String>,
    source_id: String,
    target_id: String,
    forbid: bool,
    state: tauri::State<'_, AppState>,
) -> Result<WorkbenchSnapshot, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || {
        workbench::pin_boundary_rule(&repo, &agent_dir, &source_id, &target_id, forbid).map_err(|err| err.to_string())
    })
    .await
}

#[tauri::command]
async fn read_source_file(
    repo_path: Option<String>,
    rel_path: String,
    state: tauri::State<'_, AppState>,
) -> Result<String, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    run_blocking(move || read_source_file_sync(&repo, &rel_path)).await
}

#[tauri::command]
async fn read_asset_data_url(asset_path: String) -> Result<String, String> {
    run_blocking(move || read_asset_data_url_sync(&asset_path)).await
}

#[tauri::command]
async fn trigger_capture(
    repo_path: Option<String>,
    state: tauri::State<'_, AppState>,
) -> Result<Vec<OverlayEntry>, String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    run_blocking(move || trigger_capture_sync(&repo, &agent_dir)).await
}

#[tauri::command]
fn start_watching(
    repo_path: Option<String>,
    on_patch: Channel<GraphPatch>,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    let repo = resolve_repo(repo_path, &state.default_repo);
    let agent_dir = state.agent_dir.clone();
    let generation = {
        let mut guard = state
            .watch_generation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard += 1;
        *guard
    };

    tauri::async_runtime::spawn(async move {
        let mut last_fp = workbench::workspace_fingerprint(&repo);
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let repo_clone = repo.clone();
            let next_fp = tokio::task::spawn_blocking(move || workbench::workspace_fingerprint(&repo_clone))
                .await
                .unwrap_or_else(|_| last_fp.clone());
            if next_fp == last_fp {
                continue;
            }
            last_fp = next_fp;
            let repo_scan = repo.clone();
            let agent_scan = agent_dir.clone();
            let scan_res =
                tokio::task::spawn_blocking(move || workbench::scan_repo(&repo_scan, &agent_scan, false)).await;
            if let Ok(Ok(snapshot)) = scan_res {
                let patch = GraphPatch {
                    changed_paths: vec![format!("watch-gen-{generation}")],
                    snapshot,
                };
                if on_patch.send(patch).is_err() {
                    break;
                }
            }
        }
    });
    Ok(())
}

pub(crate) fn resolve_repo(repo_path: Option<String>, fallback: &Path) -> PathBuf {
    repo_path
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn parse_cli_repo_arg() -> PathBuf {
    let args: Vec<String> = std::env::args().collect();
    if let Some(pos) = args.iter().position(|arg| arg == "--repo")
        && let Some(val) = args.get(pos + 1)
    {
        return PathBuf::from(val);
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn default_agent_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ULTRON_CODING_AGENT_DIR") {
        return PathBuf::from(custom);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".ultron").join("agent")
}

fn serve_thumb_asset(uri_path: &str) -> tauri::http::Response<Vec<u8>> {
    let decoded = percent_decode(uri_path.trim_start_matches('/'));
    let file_path = PathBuf::from(&decoded);
    let content_type = match file_path.extension().and_then(|e| e.to_str()) {
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        _ => "image/png",
    };
    match std::fs::read(&file_path) {
        Ok(bytes) => tauri::http::Response::builder()
            .status(200)
            .header("Content-Type", content_type)
            .header("Cache-Control", "max-age=60")
            .body(bytes)
            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new())),
        Err(_) => tauri::http::Response::builder()
            .status(404)
            .body(Vec::new())
            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new())),
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[idx + 1..idx + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            idx += 3;
            continue;
        }
        out.push(bytes[idx]);
        idx += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
use webkit2gtk_nvidia_quirk as _;

fn main() {
    let ael_host = Arc::new(ael_host::AelHostManager::from_env());
    let state = AppState {
        default_repo: parse_cli_repo_arg(),
        agent_dir: default_agent_dir(),
        watch_generation: Mutex::new(0),
        initial_zoom: resolve_initial_zoom(std::env::var("ULTRON_WORKBENCH_ZOOM").ok().as_deref()),
        ael_host: Arc::clone(&ael_host),
        ui_coverage_runs: Arc::new(ui_coverage::ActiveCoverageRuns::default()),
    };
    let initial_zoom = state.initial_zoom;

    let app = tauri::Builder::default()
        .manage(state)
        .setup(move |app| {
            if let Some(Err(err)) = app
                .get_webview_window("main")
                .map(|window| window.set_zoom(initial_zoom))
            {
                eprintln!("ultron-workbench-app: failed to set zoom {initial_zoom}: {err}");
            }
            Ok(())
        })
        .register_uri_scheme_protocol("thumb", |_ctx, req| serve_thumb_asset(req.uri().path()))
        .invoke_handler(tauri::generate_handler![
            get_default_repo,
            get_initial_zoom,
            load_snapshot,
            load_revision_diff,
            review_cmds::load_review_session,
            review_cmds::load_review_story_detail,
            review_cmds::load_review_file_diff,
            review_cmds::save_review_progress,
            review_cmds::ask_review_question,
            draft_ael_spec,
            run_ael_check,
            run_ael_lock,
            get_ael_file_contract,
            load_projection_comparison,
            pin_boundary,
            read_asset_data_url,
            read_source_file,
            trigger_capture,
            start_watching,
            ael_host::ael_workbench_get,
            ui_coverage::run_ui_coverage,
            ui_coverage::run_ui_properties,
            ui_coverage::latest_ui_coverage,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => {
            let shutdown_host = Arc::clone(&ael_host);
            app.run(move |_app_handle, event| {
                if matches!(event, tauri::RunEvent::Exit | tauri::RunEvent::ExitRequested { .. }) {
                    shutdown_host.shutdown_all();
                }
            });
            ael_host.shutdown_all();
        }
        Err(err) => {
            ael_host.shutdown_all();
            eprintln!("ultron-workbench-app error: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_missing_blank_or_invalid() {
        for raw in [
            None,
            Some(""),
            Some("   "),
            Some("abc"),
            Some("NaN"),
            Some("inf"),
            Some("-inf"),
            Some("1.4x"),
        ] {
            assert_eq!(resolve_initial_zoom(raw), DEFAULT_DESKTOP_ZOOM, "raw={raw:?}");
        }
    }

    #[test]
    fn accepts_in_range_and_trims_whitespace() {
        assert_eq!(resolve_initial_zoom(Some("1.0")), 1.0);
        assert_eq!(resolve_initial_zoom(Some("  1.75\n")), 1.75);
    }

    #[test]
    fn clamps_out_of_range() {
        assert_eq!(resolve_initial_zoom(Some("0.1")), MIN_DESKTOP_ZOOM);
        assert_eq!(resolve_initial_zoom(Some("-3")), MIN_DESKTOP_ZOOM);
        assert_eq!(resolve_initial_zoom(Some("9")), MAX_DESKTOP_ZOOM);
    }

    #[test]
    fn fuzz_stays_finite_and_in_bounds() {
        let alphabet: Vec<&str> = vec!["0", "1", "2", "9", ".", "-", "+", "e", "E", " ", "NaN", "inf", "x"];
        for seed in 0..50u64 {
            let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let mut next = || {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) as usize
            };
            for _ in 0..10_000 {
                let raw: String = (0..next() % 8).map(|_| alphabet[next() % alphabet.len()]).collect();
                let zoom = resolve_initial_zoom(Some(&raw));
                assert!(zoom.is_finite(), "seed={seed} raw={raw:?}");
                assert!(
                    (MIN_DESKTOP_ZOOM..=MAX_DESKTOP_ZOOM).contains(&zoom),
                    "seed={seed} raw={raw:?} zoom={zoom}"
                );
            }
        }
    }
}
