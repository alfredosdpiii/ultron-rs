//! TUI debug environment outputs (`PI_TUI_WRITE_LOG`, `PI_TUI_DEBUG_REDRAW`, `PI_TUI_DEBUG`),
//! written off-thread so nothing on the paint path blocks on disk.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use ultron_json::{JsonValue, stringify_pretty};

pub const TUI_DEBUG_ENV: &str = "PI_TUI_DEBUG";
pub const TUI_DEBUG_REDRAW_ENV: &str = "PI_TUI_DEBUG_REDRAW";

/// Filename of the redraw log inside the log directory.
pub const REDRAW_LOG_NAME: &str = "pi-tui-debug.log";

/// Local calendar timestamp (`year`, `month`, `day`, `hour`, `minute`, `second`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalStamp {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Resolve `PI_TUI_WRITE_LOG`: either the file path directly or `tui-YYYY-MM-DD_HH-MM-SS-<pid>.log`
/// inside an existing directory.
pub fn write_log_path(value: &str, is_dir: bool, at: LocalStamp, pid: u32) -> Option<PathBuf> {
    if value.is_empty() {
        return None;
    }
    if !is_dir {
        return Some(PathBuf::from(value));
    }
    let LocalStamp {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = at;
    let name = format!("tui-{year}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}-{pid}.log");
    Some(Path::new(value).join(name))
}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Build `render-<ms>-<base36(nonce)>.log`.
pub fn render_dump_name(ms: i64, nonce: u64) -> String {
    format!("render-{ms}-{}.log", base36(nonce))
}

/// Format one redraw log entry: `[<iso>] <entry>\n`.
pub fn redraw_line(iso: &str, entry: &str) -> String {
    format!("[{iso}] {entry}\n")
}

enum FileOp {
    Append(PathBuf, String),
    Create(PathBuf, String),
}

fn run_file_writer(rx: std::sync::mpsc::Receiver<FileOp>) {
    for op in rx {
        let (path, data, append) = match op {
            FileOp::Append(path, data) => (path, data, true),
            FileOp::Create(path, data) => (path, data, false),
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let opened = std::fs::OpenOptions::new()
            .create(true)
            .append(append)
            .write(true)
            .truncate(!append)
            .open(&path);
        if let Ok(mut file) = opened {
            let _ = file.write_all(data.as_bytes());
        }
    }
}

/// Appends and writes debug files on a background thread; dropping waits for queued writes.
pub struct FileWriter {
    tx: Mutex<Option<Sender<FileOp>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for FileWriter {
    fn default() -> Self {
        let (tx, rx) = channel::<FileOp>();
        let thread = std::thread::spawn(move || run_file_writer(rx));
        FileWriter {
            tx: Mutex::new(Some(tx)),
            thread: Mutex::new(Some(thread)),
        }
    }
}

impl FileWriter {
    fn send(&self, op: FileOp) {
        let guard = jsrt::sync::lock(&self.tx);
        if let Some(tx) = guard.as_ref() {
            let _ = tx.send(op);
        }
    }

    /// Wait until everything sent so far is on disk; later sends are dropped.
    pub fn finish(&self) {
        jsrt::sync::lock(&self.tx).take();
        if let Some(thread) = jsrt::sync::lock(&self.thread).take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FileWriter {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Active debug outputs enabled by environment variables.
pub struct RenderDebug {
    /// `PI_TUI_WRITE_LOG`.
    pub write_log: Option<PathBuf>,
    /// `PI_TUI_DEBUG_REDRAW=1`: directory for `pi-tui-debug.log`.
    pub redraw_dir: Option<PathBuf>,
    /// `PI_TUI_DEBUG=1`: directory for per-render dump files.
    pub dump_dir: Option<PathBuf>,
    /// Milliseconds since the epoch.
    pub clock: Box<dyn Fn() -> i64 + Send + Sync>,
    nonce: AtomicU64,
    files: FileWriter,
}

impl RenderDebug {
    /// Construct from environment lookup; returns `None` when no debug output is enabled.
    pub fn from_env(
        var: &dyn Fn(&str) -> Option<String>,
        write_log: Option<PathBuf>,
        log_dir: &Path,
        dump_dir: &Path,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Option<RenderDebug> {
        let enabled = |name: &str| var(name).as_deref() == Some("1");
        let debug = RenderDebug {
            write_log,
            redraw_dir: enabled(TUI_DEBUG_REDRAW_ENV).then(|| log_dir.to_path_buf()),
            dump_dir: enabled(TUI_DEBUG_ENV).then(|| dump_dir.to_path_buf()),
            clock,
            nonce: AtomicU64::new(0),
            files: FileWriter::default(),
        };
        let any_on =
            debug.write_log.is_some() || debug.redraw_dir.is_some() || debug.dump_dir.is_some();
        any_on.then_some(debug)
    }

    /// True when redraw reasons or differential dumps are being collected.
    pub fn traces_renders(&self) -> bool {
        self.redraw_dir.is_some() || self.dump_dir.is_some()
    }

    /// Record bytes written to the terminal.
    pub fn wrote(&self, data: &str) {
        if let Some(path) = &self.write_log {
            self.files
                .send(FileOp::Append(path.clone(), data.to_string()));
        }
    }

    /// Record one full redraw reason line.
    pub fn redraw(&self, entry: &str) {
        if let Some(dir) = &self.redraw_dir {
            let line = redraw_line(&jsrt::date::iso_string((self.clock)()), entry);
            self.files
                .send(FileOp::Append(dir.join(REDRAW_LOG_NAME), line));
        }
    }

    /// Write one differential render dump file.
    pub fn dump(&self, text: &str) {
        if let Some(dir) = &self.dump_dir {
            let ms = (self.clock)();
            let seed = (ms as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let count = self.nonce.fetch_add(1, Ordering::SeqCst);
            let mixed = seed.wrapping_add(count.wrapping_mul(0xbf58_476d_1ce4_e5b9));
            let name = render_dump_name(ms, mixed);
            self.files.send(FileOp::Create(dir.join(name), text.to_string()));
        }
    }

    /// Wait until every queued debug write is on disk.
    pub fn finish(&self) {
        self.files.finish();
    }
}

/// Snapshot values reported by a differential render dump.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderDump {
    pub first_changed: usize,
    pub viewport_top: usize,
    pub cursor_row: usize,
    pub height: usize,
    pub line_diff: i64,
    pub hardware_cursor_row: usize,
    pub render_end: usize,
    pub final_cursor_row: usize,
    pub cursor_pos: Option<(usize, usize)>,
    pub new_lines: Vec<String>,
    pub previous_lines: Vec<String>,
    /// UTF-16 length of the bytes written.
    pub written: usize,
}

fn pretty_string_array(lines: &[String]) -> String {
    let items: Vec<JsonValue> = lines.iter().cloned().map(JsonValue::String).collect();
    stringify_pretty(&JsonValue::Array(items))
}

impl RenderDump {
    /// Format the dump file text.
    pub fn text(&self) -> String {
        let cursor = match self.cursor_pos {
            Some((row, col)) => format!("{{\"row\":{row},\"col\":{col}}}"),
            None => "null".into(),
        };
        [
            format!("firstChanged: {}", self.first_changed),
            format!("viewportTop: {}", self.viewport_top),
            format!("cursorRow: {}", self.cursor_row),
            format!("height: {}", self.height),
            format!("lineDiff: {}", self.line_diff),
            format!("hardwareCursorRow: {}", self.hardware_cursor_row),
            format!("renderEnd: {}", self.render_end),
            format!("finalCursorRow: {}", self.final_cursor_row),
            format!("cursorPos: {cursor}"),
            format!("newLines.length: {}", self.new_lines.len()),
            format!("previousLines.length: {}", self.previous_lines.len()),
            String::new(),
            "=== newLines ===".into(),
            pretty_string_array(&self.new_lines),
            String::new(),
            "=== previousLines ===".into(),
            pretty_string_array(&self.previous_lines),
            String::new(),
            "=== buffer ===".into(),
            format!("[{} chars written in bounded chunks]", self.written),
        ]
        .join("\n")
    }
}
