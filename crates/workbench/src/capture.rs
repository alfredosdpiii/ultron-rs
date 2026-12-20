//! Hermetic mocked-state capture orchestrator for Flashwright UI screenshots and CLI terminal SVGs.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use proc_shim::command::Command;

use ultron_json::{from_json_str, impl_json_struct, to_json_string_pretty};

use crate::model::{CaptureMode, Error, OverlayEntry, OverlayKind, Provenance};

/// Default location of the mocked-state capture config inside a target repository.
pub const CAPTURE_CONFIG_REL_PATH: &str = ".ultron/workbench-capture.json";

/// Repo-level mocked capture specification (bootstrapped once per repo, refreshed incrementally by agents).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptureConfig {
    pub mock_env: BTreeMap<String, String>,
    pub start_command: Option<String>,
    pub base_url: Option<String>,
    pub routes: Vec<RouteCaptureTarget>,
    pub cli_commands: Vec<CliCaptureTarget>,
}

impl_json_struct!(CaptureConfig {
    default mock_env: "mock_env" = BTreeMap::new(),
    default start_command: "start_command" = None,
    default base_url: "base_url" = None,
    default routes: "routes" = Vec::new(),
    default cli_commands: "cli_commands" = Vec::new(),
});

/// One web route or Storybook story to capture via Flashwright.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteCaptureTarget {
    pub name: String,
    pub path: String,
    pub component_id: Option<String>,
}

impl_json_struct!(RouteCaptureTarget {
    required name: "name",
    required path: "path",
    default component_id: "component_id" = None,
});

/// One CLI command to run and render as a crisp terminal SVG preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliCaptureTarget {
    pub id: String,
    pub component_id: String,
    pub symbol_id: Option<String>,
    pub title: String,
    pub command: String,
    pub args: Vec<String>,
}

impl_json_struct!(CliCaptureTarget {
    required id: "id",
    required component_id: "component_id",
    default symbol_id: "symbol_id" = None,
    required title: "title",
    required command: "command",
    default args: "args" = Vec::new(),
});

/// Loads `.ultron/workbench-capture.json` if present.
pub fn load_capture_config(repo_root: &Path) -> Result<Option<CaptureConfig>, Error> {
    let path = repo_root.join(CAPTURE_CONFIG_REL_PATH);
    if !path.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path)?;
    let cfg: CaptureConfig = from_json_str(&text)?;
    Ok(Some(cfg))
}

/// Writes `.ultron/workbench-capture.json` atomically.
pub fn save_capture_config(repo_root: &Path, cfg: &CaptureConfig) -> Result<PathBuf, Error> {
    let path = repo_root.join(CAPTURE_CONFIG_REL_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = to_json_string_pretty(cfg);
    jsrt::fs::atomic_write(&path, body.as_bytes())
        .map_err(|err| Error(format!("write capture config: {err}")))?;
    Ok(path)
}

/// Runs configured CLI captures and renders each output to an SVG terminal preview under `assets_dir`.
pub fn capture_cli_overlays(
    repo_root: &Path,
    cfg: &CaptureConfig,
    assets_dir: &Path,
) -> Result<Vec<OverlayEntry>, Error> {
    fs::create_dir_all(assets_dir)?;
    let mut entries = Vec::new();
    for target in &cfg.cli_commands {
        let mut cmd = Command::new(&target.command);
        cmd.args(&target.args).current_dir(repo_root);
        for (key, val) in &cfg.mock_env {
            cmd.env(key, val);
        }
        let Ok(output) = cmd.output() else {
            continue;
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = if stdout.trim().is_empty() { stderr } else { stdout };
        let svg = render_terminal_svg(&target.title, &combined);
        let safe_name: String = target
            .id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let svg_path = assets_dir.join(format!("cli_{safe_name}.svg"));
        jsrt::fs::atomic_write(&svg_path, svg.as_bytes())
            .map_err(|err| Error(format!("write cli svg: {err}")))?;

        let flags = extract_cli_flags(&combined);
        entries.push(OverlayEntry {
            id: format!("cli:{}", target.id),
            component_id: target.component_id.clone(),
            symbol_id: target.symbol_id.clone(),
            blob_sha: String::new(),
            kind: OverlayKind::CliSnapshot,
            provenance: Provenance::Observed,
            capture_mode: Some(CaptureMode::BehaviorReplay),
            stubbed_deps: Vec::new(),
            title: target.title.clone(),
            route_or_command: format!("{} {}", target.command, target.args.join(" "))
                .trim()
                .to_string(),
            asset_path: Some(svg_path.to_string_lossy().into_owned()),
            bboxes: Vec::new(),
            flow_steps: Vec::new(),
            cli_flags: flags,
            stale: false,
        });
    }
    Ok(entries)
}

/// Invokes the Flashwright capture script (if present) and parses the resulting overlay JSON entries.
pub fn run_flashwright_capture(
    repo_root: &Path,
    script_path: &Path,
    assets_dir: &Path,
) -> Result<Vec<OverlayEntry>, Error> {
    if !script_path.exists() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(assets_dir)?;
    let manifest_out = assets_dir.join("flashwright-manifest.json");
    let status = Command::new("node")
        .arg(script_path)
        .arg("--repo")
        .arg(repo_root)
        .arg("--out")
        .arg(assets_dir)
        .arg("--manifest")
        .arg(&manifest_out)
        .status()?;
    if !status.success() {
        return Err(Error(format!("flashwright capture exited with status {status}")));
    }
    if !manifest_out.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(&manifest_out)?;
    let parsed: Vec<OverlayEntry> = from_json_str(&raw)?;
    Ok(parsed)
}

/// Renders plain/help terminal text into a crisp dark AEL-styled SVG snapshot.
#[must_use]
pub fn render_terminal_svg(title: &str, text: &str) -> String {
    let lines: Vec<&str> = text.lines().take(28).collect();
    let height = 56 + (lines.len() * 18);
    let escaped_title = escape_xml(title);
    let mut body = String::with_capacity(1024);
    body.push_str(&format!(
        concat!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" "##,
            r##"width="680" height="{h}" viewBox="0 0 680 {h}">"##,
            "\n",
            r##"<rect width="680" height="{h}" rx="6" fill="#111111" stroke="#2a2a2a"/>"##,
            "\n",
            r##"<rect width="680" height="28" rx="6" fill="#181818"/>"##,
            "\n",
            r##"<text x="14" y="18" fill="#a8a29e" font-family="monospace" font-size="11">"##,
            "{title}</text>\n",
        ),
        h = height,
        title = escaped_title,
    ));

    for (idx, line) in lines.iter().enumerate() {
        let y = 48 + (idx * 18);
        let clipped: String = line.chars().take(88).collect();
        let escaped_line = escape_xml(&clipped);
        body.push_str(&format!(
            concat!(
                r##"<text x="14" y="{y}" fill="#e7e5e4" "##,
                r##"font-family="monospace" font-size="12" xml:space="preserve">"##,
                "{line}</text>\n",
            ),
            y = y,
            line = escaped_line,
        ));
    }
    body.push_str("</svg>\n");
    body
}

fn extract_cli_flags(help_text: &str) -> Vec<String> {
    let mut flags = Vec::new();
    for token in help_text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, ',' | '[' | ']' | '(' | ')' | '<' | '>'));
        if cleaned.starts_with("--")
            && cleaned.len() > 2
            && !flags.iter().any(|existing| existing == cleaned)
        {
            flags.push(cleaned.to_string());
        }
        if flags.len() >= 16 {
            break;
        }
    }
    flags
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
