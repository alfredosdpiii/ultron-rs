//! System clipboard off the paint path: `wl-copy`/`wl-paste`/`xclip`/`xsel` CLI tools and
//! OSC 52 fallback, driven by a background [`ClipboardService`] thread.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use crate::service::ServiceThread;

/// A clipboard image: raw bytes and normalized base MIME type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

/// Clipboard access trait. Implementations may block; only the service thread calls them.
pub trait Clipboard: Send {
    fn get_text(&mut self) -> Result<String, String>;
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    fn get_image(&mut self) -> Result<ClipboardImage, String>;
    fn copy_checked(&mut self, text: &str) -> Result<Option<String>, String> {
        self.set_text(text).map(|()| None)
    }
}

/// CLI-backed system clipboard (`wl-copy`/`wl-paste`, `xclip`, `xsel`, PowerShell under WSL,
/// and OSC 52 fallback).
pub struct SystemClipboard {
    path: Option<String>,
    vars: Vec<(String, String)>,
}

impl SystemClipboard {
    pub fn new() -> Self {
        Self::with_env(std::env::var("PATH").ok(), std::env::vars().collect())
    }

    /// Kept for API parity; no-op since native `arboard` is replaced by CLI tools.
    pub fn with_native_images(self) -> Self {
        self
    }

    /// Clipboard whose helper tools come from `path` and whose decisions read `vars`.
    pub fn with_env(path: Option<String>, vars: Vec<(String, String)>) -> Self {
        Self { path, vars }
    }
}

impl Default for SystemClipboard {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate a fresh `pi-wsl-clip-<pid>-<nanos>-<seq>.<extension>` path in the temp dir.
pub(crate) fn wsl_temp_file(extension: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |dur| dur.as_nanos());
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let pid = std::process::id();
    jsrt::fs::temp_dir().join(format!("pi-wsl-clip-{pid}-{nanos}-{seq}.{extension}"))
}

const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(5);

fn linux_paste_commands(
    var: &dyn Fn(&str) -> Option<String>,
) -> Vec<(&'static str, &'static [&'static str])> {
    let is_set = |name: &str| var(name).is_some_and(|val| !val.is_empty());
    let mut commands: Vec<(&'static str, &'static [&'static str])> = Vec::new();
    if is_set("TERMUX_VERSION") {
        commands.push(("termux-clipboard-get", &[]));
    }
    if is_set("WAYLAND_DISPLAY") {
        commands.push(("wl-paste", &["--no-newline"]));
    }
    if is_set("DISPLAY") {
        commands.push(("xclip", &["-selection", "clipboard", "-o"]));
        commands.push(("xsel", &["--clipboard", "--output"]));
    }
    commands
}

impl SystemClipboard {
    fn var(&self, name: &str) -> Option<String> {
        self.vars
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, val)| val.clone())
    }

    fn try_linux_paste(&self) -> Option<String> {
        if jsrt::process::platform() != "linux" {
            return None;
        }
        let commands = linux_paste_commands(&|name| self.var(name));
        for (command, args) in commands {
            let output = tui_ansi::proc::run(
                command,
                self.path.as_deref(),
                args,
                None,
                Some(CLIPBOARD_READ_TIMEOUT),
            );
            if let Some(bytes) = output {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
        None
    }
}

impl Clipboard for SystemClipboard {
    fn get_text(&mut self) -> Result<String, String> {
        if let Some(text) = self.try_linux_paste() {
            return Ok(text);
        }
        Err("clipboard unavailable".to_string())
    }

    fn copy_checked(&mut self, text: &str) -> Result<Option<String>, String> {
        let vars = &self.vars;
        let var = |name: &str| {
            vars.iter()
                .find(|(key, _)| key == name)
                .map(|(_, val)| val.clone())
        };
        let env = crate::clipboard_copy::CopyEnv {
            platform: jsrt::process::platform(),
            var: &var,
            proc_version: std::fs::read_to_string("/proc/version").ok(),
        };
        let mut io = crate::clipboard_copy::SystemCopyIo::new(self.path.clone());
        crate::clipboard_copy::copy_to_clipboard(text, &env, &mut io)
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.copy_checked(text).map(|_| ())
    }

    fn get_image(&mut self) -> Result<ClipboardImage, String> {
        use crate::clipboard_image::{ImageRead, ImageSources};

        let path = self.path.clone();
        let vars = self.vars.clone();
        let var = |name: &str| {
            vars.iter()
                .find(|(key, _)| key == name)
                .map(|(_, val)| val.clone())
        };
        let proc_version = std::fs::read_to_string("/proc/version").ok();
        let mut run = |program: &str, args: &[&str]| {
            tui_ansi::proc::run(program, path.as_deref(), args, None, None)
        };
        let mut native = || ImageRead::Failed;
        let temp_file = || wsl_temp_file("png");
        let sources = ImageSources {
            platform: jsrt::process::platform(),
            var: &var,
            proc_version: proc_version.as_deref(),
            run: &mut run,
            native: &mut native,
            temp_file: &temp_file,
        };
        match crate::clipboard_image::read_clipboard_image(sources) {
            ImageRead::Image { bytes, mime_type } => Ok(ClipboardImage { bytes, mime_type }),
            _ => Err("no image on the clipboard".to_string()),
        }
    }
}

/// Reply produced by a [`ClipboardService`] operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardReply {
    Text(String),
    Image {
        data: String,
        mime_type: String,
    },
    Error(String),
    Copied(Result<Option<String>, String>),
}

/// Which read operation to perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardRead {
    Text,
    Image,
    ImageOrText,
}

enum Job {
    Copy(String),
    CopyChecked(String),
    Read(ClipboardRead),
}

/// Background thread owning the clipboard; `copy` and `request` return immediately.
pub struct ClipboardService {
    thread: ServiceThread<Job>,
    replies: Receiver<ClipboardReply>,
}

fn handle_clipboard_job<C: Clipboard>(clipboard: &mut C, job: Job) -> Option<ClipboardReply> {
    let result = match job {
        Job::Copy(text) => {
            let _ = clipboard.set_text(&text);
            return None;
        }
        Job::CopyChecked(text) => Ok(ClipboardReply::Copied(clipboard.copy_checked(&text))),
        Job::Read(ClipboardRead::Text) => clipboard.get_text().map(ClipboardReply::Text),
        Job::Read(ClipboardRead::Image) => clipboard.get_image().map(image_reply),
        Job::Read(ClipboardRead::ImageOrText) => clipboard
            .get_image()
            .map(image_reply)
            .or_else(|_| clipboard.get_text().map(ClipboardReply::Text)),
    };
    Some(result.unwrap_or_else(ClipboardReply::Error))
}

fn run_clipboard_loop<C: Clipboard>(
    mut clipboard: C,
    jobs: crate::service::Jobs<Job>,
    reply_tx: mpsc::Sender<ClipboardReply>,
) {
    for job in jobs {
        let Some(reply) = handle_clipboard_job(&mut clipboard, job) else {
            continue;
        };
        if reply_tx.send(reply).is_err() {
            break;
        }
    }
}

impl ClipboardService {
    pub fn spawn<C: Clipboard + 'static>(clipboard: C) -> std::io::Result<Self> {
        let (reply_tx, replies) = mpsc::channel();
        let thread = ServiceThread::spawn("clipboard", move |jobs| {
            run_clipboard_loop(clipboard, jobs, reply_tx);
        })?;
        Ok(Self { thread, replies })
    }

    pub fn system() -> std::io::Result<Self> {
        Self::spawn(SystemClipboard::new())
    }

    pub fn copy(&self, text: &str) {
        self.thread.send(Job::Copy(text.to_string()));
    }

    pub fn copy_checked(&self, text: &str) {
        self.thread.send(Job::CopyChecked(text.to_string()));
    }

    pub fn request(&self, read: ClipboardRead) {
        self.thread.send(Job::Read(read));
    }

    pub fn try_reply(&self) -> Option<ClipboardReply> {
        self.replies.try_recv().ok()
    }

    pub fn replies(&self) -> &Receiver<ClipboardReply> {
        &self.replies
    }

    pub fn yank_sink(&self) -> Box<dyn FnMut(&str)> {
        let tx = self.thread.sender();
        Box::new(move |text: &str| tx.send(Job::Copy(text.to_string())))
    }

    pub fn shutdown(self) {
        self.thread.shutdown();
    }
}

fn image_reply(image: ClipboardImage) -> ClipboardReply {
    ClipboardReply::Image {
        data: ultron_encoding::base64::encode(&image.bytes),
        mime_type: image.mime_type,
    }
}

#[cfg(test)]
mod tests {
    use super::linux_paste_commands;

    #[test]
    fn linux_paste_prefers_wayland_x11() {
        let vars = |name: &str| match name {
            "WAYLAND_DISPLAY" => Some("wayland-1".into()),
            "DISPLAY" => Some(":0".into()),
            _ => None,
        };
        let commands = linux_paste_commands(&vars);
        let names: Vec<&str> = commands.iter().map(|(cmd, _)| *cmd).collect();
        assert_eq!(names, vec!["wl-paste", "xclip", "xsel"]);
        assert_eq!(commands[0].1, &["--no-newline"]);
    }
}
