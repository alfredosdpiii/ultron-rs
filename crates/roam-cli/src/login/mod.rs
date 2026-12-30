//! `ultron-roam login [--link] [--pi <name> | --dir <path>] [--public-host <name>] [--json]`:
//! mints a fresh single-use owner sign-in link over the instance's local control socket and
//! renders a scannable deterministic ANSI/Unicode terminal QR code.

pub mod radius;
pub mod terminal_qr;

pub use radius::{LoginMode, RadiusLoginReport, RadiusLogoutReport, run_logout, run_radius_login};

pub use terminal_qr::{
    QR_ANSI_DARK, QR_ANSI_LIGHT, QR_QUIET_ZONE, QR_UPPER_HALF, QrError, decode_qr_modules, decode_terminal_qr,
    encode_qr_modules, render_terminal_qr,
};

use crate::CliOutput;
use crate::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_server::{ASK_TIMEOUT, LocalAnswer, LocalReply, LocalRequest, ask_socket};
use serde::Serialize;
use serde_json::json;
use std::fmt::Write as _;

const DEFAULT_TERMINAL_COLUMNS: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginLinkReport {
    pub ok: bool,
    pub link_id: String,
    pub url: String,
    pub expires_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr: Option<Vec<String>>,
}

pub fn run_login(
    selector: &InstanceSelector,
    mode: LoginMode,
    radius_url: Option<&str>,
    public_host: Option<&str>,
    json_out: bool,
    env: &PathEnv,
) -> CliOutput {
    match mode {
        LoginMode::Radius => return run_radius_login(selector, radius_url, json_out, env),
        LoginMode::Auto if radius_url.is_some() || radius::is_radius_connected(selector, env) => {
            return run_radius_login(selector, radius_url, json_out, env);
        }
        LoginMode::Local | LoginMode::Auto => {}
    }
    let report = match fetch_login_report(selector, public_host, env) {
        Ok(r) => r,
        Err(msg) => return CliOutput::err(1, format!("ultron-roam login: {msg}")),
    };
    if json_out {
        return CliOutput::from_json(&report, "login");
    }
    let mut out = String::new();
    let _ = writeln!(&mut out, "Open this one-time owner link (valid for 10 minutes):");
    let _ = writeln!(&mut out, "  {}", report.url);
    if let Some(lines) = report.qr {
        let _ = writeln!(&mut out);
        for line in lines {
            let _ = writeln!(&mut out, "{line}");
        }
    }
    CliOutput::ok(out)
}

pub fn fetch_login_report(
    selector: &InstanceSelector,
    public_host: Option<&str>,
    env: &PathEnv,
) -> Result<LoginLinkReport, String> {
    let paths = resolve_instance_paths(selector, env).map_err(|e| e.to_string())?;
    let request = LocalRequest::Command {
        name: "owner-link".to_owned(),
        args: public_host.map(|h| json!({ "publicHost": h })),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime error: {e}"))?;
    let reply = rt
        .block_on(ask_socket(
            &paths.socket_path,
            paths.runtime_dir.as_deref(),
            env.platform.max_sun_path_bytes(),
            &request,
            ASK_TIMEOUT,
        ))
        .map_err(|e| format!("could not reach running server ({e})"))?;
    let value = match reply {
        LocalReply::Answered(answer) => match *answer {
            LocalAnswer::Answer { value } => value,
            LocalAnswer::Error { code, message } => return Err(format!("server error ({code}): {message}")),
            other => return Err(format!("unexpected server reply: {other:?}")),
        },
        other => return Err(format!("unexpected local reply: {other:?}")),
    };
    let url = value
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "server reply missing `url`".to_owned())?
        .to_owned();
    let link_id = value.get("linkId").and_then(|v| v.as_str()).unwrap_or("").to_owned();
    let expires_at_ms = value
        .get("expiresAtMs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let cols = std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(DEFAULT_TERMINAL_COLUMNS);
    let qr = render_terminal_qr(&url, cols).map_err(|e| format!("QR generation failed: {e}"))?;
    Ok(LoginLinkReport {
        ok: true,
        link_id,
        url,
        expires_at_ms,
        qr,
    })
}
