//! Copying text to the system clipboard via platform CLI tools (`wl-copy`, `xclip`, `xsel`,
//! `termux-clipboard-set`, `pbcopy`, `clip`), WSL PowerShell, and OSC 52 fallback.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const MAX_OSC52_ENCODED_LENGTH: usize = 100_000;

/// Environment inputs for clipboard copy decisions.
pub struct CopyEnv<'a> {
    pub platform: &'a str,
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub proc_version: Option<String>,
}

impl CopyEnv<'_> {
    fn is_set(&self, name: &str) -> bool {
        (self.var)(name).is_some_and(|val| !val.is_empty())
    }
}

/// Side-effect boundary for clipboard copies (injected in tests).
pub trait CopyIo {
    fn native_set_text(&mut self, text: &str) -> Option<Result<(), String>>;
    fn run(
        &mut self,
        command: &str,
        args: &[String],
        input: Option<&str>,
        timeout_ms: u64,
    ) -> Option<Vec<u8>>;
    fn write_temp(&mut self, text: &str) -> Result<PathBuf, String>;
    fn remove(&mut self, path: &Path);
}

fn is_remote_session(env: &CopyEnv) -> bool {
    env.is_set("SSH_CONNECTION") || env.is_set("SSH_CLIENT") || env.is_set("MOSH_CONNECTION")
}

/// Encode `text` as an OSC 52 clipboard sequence, or `None` if it exceeds the byte cap.
pub fn osc52(text: &str) -> Option<String> {
    let encoded = ultron_encoding::base64::encode(text.as_bytes());
    (encoded.len() <= MAX_OSC52_ENCODED_LENGTH).then(|| format!("\x1b]52;c;{encoded}\x07"))
}

fn copy_via_windows_clipboard(text: &str, io: &mut dyn CopyIo) -> bool {
    let Ok(file) = io.write_temp(text) else {
        return false;
    };
    let copied = run_wsl_powershell(&file, io).is_some();
    io.remove(&file);
    copied
}

fn run_wsl_powershell(file: &Path, io: &mut dyn CopyIo) -> Option<Vec<u8>> {
    let win_args = vec!["-w".to_string(), file.display().to_string()];
    let win = io.run("wslpath", &win_args, None, 1000)?;
    let win_path = String::from_utf8_lossy(&win).trim().to_string();
    if win_path.is_empty() {
        return None;
    }
    let escaped = win_path.replace('\'', "''");
    let script = format!(
        "Set-Clipboard -Value ([System.IO.File]::ReadAllText('{escaped}', [System.Text.Encoding]::UTF8))"
    );
    let ps_args = vec!["-NoProfile".to_string(), "-Command".to_string(), script];
    io.run("powershell.exe", &ps_args, None, 5000)
}

fn linux_commands(env: &CopyEnv) -> Vec<(&'static str, &'static [&'static str])> {
    let mut commands: Vec<(&'static str, &'static [&'static str])> = Vec::new();
    if env.is_set("TERMUX_VERSION") {
        commands.push(("termux-clipboard-set", &[]));
    }
    if env.is_set("WAYLAND_DISPLAY") {
        commands.push(("wl-copy", &[]));
    }
    if env.is_set("DISPLAY") {
        commands.push(("xclip", &["-selection", "clipboard"]));
        commands.push(("xsel", &["--clipboard", "--input"]));
    }
    commands
}

fn platform_commands(env: &CopyEnv) -> Vec<(&'static str, &'static [&'static str])> {
    match env.platform {
        "darwin" => vec![("pbcopy", &[])],
        "win32" => vec![("clip", &[])],
        _ => linux_commands(env),
    }
}

fn try_commands(text: &str, env: &CopyEnv, io: &mut dyn CopyIo) -> bool {
    for (command, args) in platform_commands(env) {
        let owned_args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
        if io.run(command, &owned_args, Some(text), 5000).is_some() {
            return true;
        }
    }
    false
}

fn try_direct_copy(text: &str, env: &CopyEnv, io: &mut dyn CopyIo) -> bool {
    if env.platform != "linux" && matches!(io.native_set_text(text), Some(Ok(()))) {
        return true;
    }
    try_commands(text, env, io)
}

fn try_wsl_copy(text: &str, env: &CopyEnv, io: &mut dyn CopyIo) -> (bool, Option<String>) {
    let is_wsl = crate::clipboard_image::is_wsl(env.var, env.proc_version.as_deref());
    if env.platform != "linux" || !is_wsl {
        return (false, None);
    }
    let emitted = if env.is_set("WT_SESSION") {
        osc52(text)
    } else {
        None
    };
    let copied = emitted.is_some() || copy_via_windows_clipboard(text, io);
    (copied, emitted)
}

fn is_headless_linux(env: &CopyEnv) -> bool {
    env.platform == "linux"
        && !env.is_set("DISPLAY")
        && !env.is_set("WAYLAND_DISPLAY")
        && !env.is_set("TERMUX_VERSION")
}

fn try_osc52_fallback(
    text: &str,
    env: &CopyEnv,
    copied: &mut bool,
    emitted: &mut Option<String>,
) -> bool {
    let needs_osc52 = is_remote_session(env) || (!*copied && is_headless_linux(env));
    if emitted.is_some() || !needs_osc52 {
        return false;
    }
    match osc52(text) {
        Some(sequence) => {
            *emitted = Some(sequence);
            *copied = true;
            false
        }
        None => true,
    }
}

fn unavailable_error(env: &CopyEnv, oversized: bool) -> String {
    if oversized {
        return "Clipboard unavailable: text exceeds the OSC 52 size limit".into();
    }
    if env.platform == "linux" {
        if env.is_set("TERMUX_VERSION") {
            return "Clipboard unavailable: install the Termux:API app and `termux-api` package"
                .into();
        }
        if env.is_set("WAYLAND_DISPLAY") {
            return "Clipboard unavailable: install `wl-clipboard` (`wl-copy`) or check Wayland access"
                .into();
        }
        if env.is_set("DISPLAY") {
            return "Clipboard unavailable: install `xclip` or `xsel`, or check X11 access".into();
        }
    }
    "Clipboard unavailable".into()
}

/// Copy `text` to the system clipboard; returns `Ok(Some(osc52))` when an OSC 52 sequence
/// should be emitted to the terminal, `Ok(None)` on direct copy, or an error string.
pub fn copy_to_clipboard(
    text: &str,
    env: &CopyEnv,
    io: &mut dyn CopyIo,
) -> Result<Option<String>, String> {
    let mut copied = try_direct_copy(text, env, io);
    let mut emitted = None;
    if !copied {
        (copied, emitted) = try_wsl_copy(text, env, io);
    }
    let oversized = try_osc52_fallback(text, env, &mut copied, &mut emitted);
    if copied {
        Ok(emitted)
    } else {
        Err(unavailable_error(env, oversized))
    }
}

/// Real CLI-based copy implementation (uses platform clipboard binaries found on `path`).
pub struct SystemCopyIo {
    pub path: Option<String>,
}

impl SystemCopyIo {
    pub fn new(path: Option<String>) -> Self {
        Self { path }
    }
}

impl CopyIo for SystemCopyIo {
    fn native_set_text(&mut self, _text: &str) -> Option<Result<(), String>> {
        None
    }

    fn run(
        &mut self,
        command: &str,
        args: &[String],
        input: Option<&str>,
        timeout_ms: u64,
    ) -> Option<Vec<u8>> {
        tui_ansi::proc::run(
            command,
            self.path.as_deref(),
            args,
            input,
            Some(Duration::from_millis(timeout_ms)),
        )
    }

    fn write_temp(&mut self, text: &str) -> Result<PathBuf, String> {
        let path = crate::clipboard::wsl_temp_file("txt");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|err| err.to_string())?;
        file.write_all(text.as_bytes())
            .map_err(|err| err.to_string())?;
        Ok(path)
    }

    fn remove(&mut self, path: &Path) {
        let _ = std::fs::remove_file(path);
    }
}
