//! Shared test helpers: RAII temporary directories, JSON builders, and fake herdr socket server.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use herdr::Pane;
use ultron_json::{JsonMap, JsonValue, parse, stringify_exact};

pub const HANG_GUARD: Duration = Duration::from_secs(120);

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory removed when dropped.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{id}"));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn json_obj(entries: impl IntoIterator<Item = (&'static str, JsonValue)>) -> JsonValue {
    let map: JsonMap = entries
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
    JsonValue::Object(map)
}

pub fn json_arr(items: impl IntoIterator<Item = JsonValue>) -> JsonValue {
    JsonValue::Array(items.into_iter().collect())
}

/// A fake herdr server: reads each request line, replies with `{"id", "result": {}}`.
pub fn fake_herdr(path: &Path) -> mpsc::Receiver<JsonValue> {
    let listener = UnixListener::bind(path).expect("bind fake herdr socket");
    let (sender, receiver) = mpsc::channel();

    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(mut stream) = incoming else { return };
            let mut line = String::new();
            let cloned = stream.try_clone().expect("clone stream");
            if BufReader::new(cloned).read_line(&mut line).is_err() {
                continue;
            }
            let request = parse(&line).expect("parse request json");
            let id = request.get("id").cloned().unwrap_or(JsonValue::Null);
            let reply = json_obj([("id", id), ("result", JsonValue::Object(JsonMap::new()))]);
            let _ = writeln!(stream, "{}", stringify_exact(&reply));
            if sender.send(request).is_err() {
                return;
            }
        }
    });

    receiver
}

pub fn next_request(receiver: &mpsc::Receiver<JsonValue>) -> JsonValue {
    receiver
        .recv_timeout(HANG_GUARD)
        .expect("a herdr request")
}

pub fn test_pane(socket: &Path) -> Pane {
    Pane {
        socket: socket.to_path_buf(),
        pane_id: "w1:t1:p3".into(),
        debug: false,
    }
}
