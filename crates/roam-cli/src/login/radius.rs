//! Radius login (`ultron-roam login --radius [--radius-url <url>]`) and sign-out
//! (`ultron-roam logout`) over the running instance's local control socket.

use crate::CliOutput;
use crate::login::terminal_qr::render_terminal_qr;
use crate::paths::{InstanceSelector, PathEnv, resolve_instance_paths};
use roam_server::{ASK_TIMEOUT, LocalAnswer, LocalReply, LocalRequest, ask_socket};
use serde::Serialize;
use serde_json::{Value, json};
use std::fmt::Write as _;

const DEFAULT_TERMINAL_COLUMNS: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginMode {
    Auto,
    Local,
    Radius,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusLoginReport {
    pub ok: bool,
    pub mode: &'static str,
    pub already_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RadiusLogoutReport {
    pub ok: bool,
    pub relay_disabled: bool,
    pub local_sessions_revoked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_account_id: Option<String>,
}

pub fn send_local_command(
    selector: &InstanceSelector,
    name: &str,
    args: Option<Value>,
    env: &PathEnv,
) -> Result<Value, String> {
    let paths = resolve_instance_paths(selector, env).map_err(|e| e.to_string())?;
    let request = LocalRequest::Command {
        name: name.to_owned(),
        args,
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
    match reply {
        LocalReply::Answered(answer) => match *answer {
            LocalAnswer::Answer { value } => Ok(value),
            LocalAnswer::Error { code, message } => Err(format!("server error ({code}): {message}")),
            other => Err(format!("unexpected server reply: {other:?}")),
        },
        other => Err(format!("unexpected local reply: {other:?}")),
    }
}

pub fn is_radius_connected(selector: &InstanceSelector, env: &PathEnv) -> bool {
    let Ok(status) = send_local_command(selector, "radius.status", None, env) else {
        return false;
    };
    status.get("state").and_then(|s| s.get("state")).and_then(Value::as_str) == Some("connected")
}

pub fn run_radius_login(
    selector: &InstanceSelector,
    radius_url: Option<&str>,
    json_out: bool,
    env: &PathEnv,
) -> CliOutput {
    let report = match fetch_radius_login_report(selector, radius_url, env) {
        Ok(r) => r,
        Err(msg) => return CliOutput::err(1, format!("ultron-roam login --radius: {msg}")),
    };
    if json_out {
        return CliOutput::from_json(&report, "login");
    }
    let mut out = String::new();
    if report.already_connected {
        let _ = writeln!(&mut out, "This installation is already signed in to Radius.");
        if let Some(origin) = &report.origin {
            let _ = writeln!(&mut out, "  {origin}");
        }
    } else if let Some(url) = &report.authorize_url {
        let _ = writeln!(&mut out, "Approve this installation in Radius:");
        let _ = writeln!(&mut out, "  {url}");
    }
    if let Some(lines) = report.qr {
        let _ = writeln!(&mut out);
        for line in lines {
            let _ = writeln!(&mut out, "{line}");
        }
    }
    CliOutput::ok(out)
}

fn terminal_columns() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(DEFAULT_TERMINAL_COLUMNS)
}

fn connected_radius_report(status: &Value, cols: usize) -> Option<RadiusLoginReport> {
    if status.get("state").and_then(|s| s.get("state")).and_then(Value::as_str) != Some("connected") {
        return None;
    }
    let origin = status.get("origin").and_then(Value::as_str).map(str::to_owned);
    let qr = origin
        .as_deref()
        .and_then(|url| render_terminal_qr(url, cols).ok().flatten());
    Some(RadiusLoginReport {
        ok: true,
        mode: "radius",
        already_connected: true,
        attempt_id: None,
        authorize_url: None,
        nonce: None,
        device_id: None,
        origin,
        qr,
    })
}

fn fetch_radius_login_report(
    selector: &InstanceSelector,
    radius_url: Option<&str>,
    env: &PathEnv,
) -> Result<RadiusLoginReport, String> {
    let cols = terminal_columns();
    if radius_url.is_none()
        && let Ok(status) = send_local_command(selector, "radius.status", None, env)
        && let Some(report) = connected_radius_report(&status, cols)
    {
        return Ok(report);
    }
    let args = json!({
        "gatewayUrl": radius_url,
        "deviceId": "roam-cli-device",
    });
    let value = send_local_command(selector, "radius.login.start", Some(args), env)?;
    let authorize_url = value
        .get("authorizeUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| "server reply missing `authorizeUrl`".to_owned())?
        .to_owned();
    let qr = render_terminal_qr(&authorize_url, cols).map_err(|e| format!("QR generation failed: {e}"))?;
    Ok(RadiusLoginReport {
        ok: true,
        mode: "radius",
        already_connected: false,
        attempt_id: value.get("attemptId").and_then(Value::as_str).map(str::to_owned),
        authorize_url: Some(authorize_url),
        nonce: value.get("nonce").and_then(Value::as_str).map(str::to_owned),
        device_id: value.get("deviceId").and_then(Value::as_str).map(str::to_owned),
        origin: None,
        qr,
    })
}

pub fn run_logout(selector: &InstanceSelector, json_out: bool, env: &PathEnv) -> CliOutput {
    let value = match send_local_command(selector, "radius.logout", None, env) {
        Ok(v) => v,
        Err(msg) => return CliOutput::err(1, format!("ultron-roam logout: {msg}")),
    };
    let report = RadiusLogoutReport {
        ok: value.get("ok").and_then(Value::as_bool).unwrap_or(true),
        relay_disabled: value.get("relayDisabled").and_then(Value::as_bool).unwrap_or(true),
        local_sessions_revoked: value
            .get("localSessionsRevoked")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        previous_account_id: value
            .get("previousAccountId")
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    if json_out {
        return CliOutput::from_json(&report, "logout");
    }
    let mut out = String::new();
    let _ = writeln!(
        &mut out,
        "Signed out of Radius (relay disabled; local browser sessions remain active)."
    );
    CliOutput::ok(out)
}
