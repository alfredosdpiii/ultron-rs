//! Node's `fs` error messages (`ENOENT: no such file or directory, open '<path>'`) and shared atomic file writes.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The message of a failed `syscall` (`open`, `stat`, ...) on `path`. A directory read as a file fails as Node's
/// `read` does; other errors keep the OS's text with Node's `, <syscall> '<path>'` suffix.
pub fn error_message(error: &io::Error, syscall: &str, path: &Path) -> String {
    let path = path.display();
    match error.kind() {
        io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, {syscall} '{path}'"),
        io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, {syscall} '{path}'"),
        io::ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory, read".into(),
        _ => format!("{error}, {syscall} '{path}'"),
    }
}

fn unique_temp_path(path: &Path) -> PathBuf {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.{pid}.{seq}.tmp"))
}

/// A unique sibling temp file of `target` for streaming writes, renamed over the target by `persist` and removed on
/// drop otherwise.
pub struct TempFile {
    file: File,
    path: PathBuf,
    persisted: bool,
}

impl TempFile {
    pub fn create(target: &Path) -> io::Result<Self> {
        let path = unique_temp_path(target);
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
        Ok(Self {
            file,
            path,
            persisted: false,
        })
    }

    pub fn file(&self) -> &File {
        &self.file
    }

    /// Renames the temp file over `target` and returns a handle on the file it wrote.
    pub fn persist(mut self, target: &Path) -> io::Result<File> {
        let file = self.file.try_clone()?;
        std::fs::rename(&self.path, target)?;
        self.persisted = true;
        Ok(file)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.persisted {
            // Best effort: a temp file left behind is an unreferenced dotfile that no reader opens.
            std::fs::remove_file(&self.path).ok();
        }
    }
}

/// Atomically writes `content` to `path` via a unique sibling temporary file and rename, creating missing parent
/// directories and removing the temporary file if writing or renaming fails.
pub fn atomic_write(path: &Path, content: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let temp = unique_temp_path(path);
    let result = std::fs::write(&temp, content.as_ref()).and_then(|()| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Atomically writes `content` to `path` with explicit Unix file permissions `mode` (e.g. `0o600`), creating missing
/// parent directories and cleaning up the temporary file on error.
pub fn atomic_write_mode(path: &Path, content: impl AsRef<[u8]>, mode: u32) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let temp = unique_temp_path(path);
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(&temp)?;
            file.write_all(content.as_ref())?;
            drop(file);
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode))?;
        }
        #[cfg(not(unix))]
        {
            let _ = mode;
            std::fs::write(&temp, content.as_ref())?;
        }
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn trim_trailing_slash(raw: String) -> PathBuf {
    if raw.len() > 1 {
        PathBuf::from(raw.trim_end_matches('/'))
    } else {
        PathBuf::from(raw)
    }
}

/// `/tmp` or anything below it, after lexically resolving `.`, `..` and repeated slashes.
fn under_system_tmp(path: &Path) -> bool {
    use std::path::Component;
    let mut normal = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }
    normal.starts_with("/tmp")
}

/// Disk-backed temporary directory for Ultron scratch files; `/tmp` is a `tmpfs`, so it is never the answer:
/// 1. `ULTRON_TMPDIR` when set and non-empty.
/// 2. `TMPDIR` when set, non-empty, and neither `/tmp` nor below it.
/// 3. `<ULTRON_CODING_AGENT_DIR>/tmp` or `<HOME>/.ultron/agent/tmp` when `HOME` is set.
/// 4. `<XDG_CACHE_HOME>/ultron/tmp` when that is set.
///
/// None when none of them is set: there is no fallback to the system temp directory.
pub fn resolve_temp_dir(var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |key: &str| var(key).filter(|v| !v.is_empty());
    if let Some(dir) = set("ULTRON_TMPDIR") {
        return Some(trim_trailing_slash(dir));
    }
    if let Some(path) = set("TMPDIR").map(trim_trailing_slash)
        && !under_system_tmp(&path)
    {
        return Some(path);
    }
    if let Some(home) = set("HOME") {
        let agent_dir = match set("ULTRON_CODING_AGENT_DIR") {
            Some(dir) => PathBuf::from(crate::path::normalize_path(&dir, &home)),
            None => PathBuf::from(&home).join(".ultron").join("agent"),
        };
        return Some(agent_dir.join("tmp"));
    }
    set("XDG_CACHE_HOME").map(|cache| PathBuf::from(cache).join("ultron").join("tmp"))
}

/// [`resolve_temp_dir`] over an injected environment `var`, else [`temp_dir`] (the process's own), created on demand.
pub fn temp_dir_for(var: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    match resolve_temp_dir(var) {
        Some(dir) => {
            let _ = ensure_temp_dir(&dir);
            dir
        }
        None => temp_dir(),
    }
}

/// Ensure `dir` exists (0700 on Unix).
pub fn ensure_temp_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// [`resolve_temp_dir`] over the process environment, created on demand.
///
/// # Panics
/// When the process has none of `ULTRON_TMPDIR`, a `TMPDIR` outside `/tmp`, `HOME` or `XDG_CACHE_HOME`; the
/// `ultron` binary refuses to start in that environment, so it never gets here.
pub fn temp_dir() -> PathBuf {
    let dir = resolve_temp_dir(&|key| std::env::var(key).ok())
        .expect("no temporary directory: set HOME, XDG_CACHE_HOME or ULTRON_TMPDIR (/tmp is never used)");
    let _ = ensure_temp_dir(&dir);
    dir
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "jsrt-fs-test-{}-{}",
                std::process::id(),
                crate::random::uuid_v4()
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn atomic_write_creates_parents_and_replaces_content() {
        let dir = TempDir::new();
        let target = dir.0.join("nested/state.json");
        atomic_write(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");
        atomic_write(&target, b"second").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second");
        let entries: Vec<_> = std::fs::read_dir(target.parent().unwrap()).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "no temporary files left behind");
    }

    #[test]
    fn temp_file_persist_replaces_target_and_drop_leaves_nothing() {
        let dir = TempDir::new();
        let target = dir.0.join("index.v2");
        std::fs::write(&target, b"old").unwrap();
        let temp = TempFile::create(&target).unwrap();
        temp.file().write_all(b"new").unwrap();
        let file = temp.persist(&target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        assert_eq!(file.metadata().unwrap().len(), 3, "returned handle is the written file");

        let abandoned = TempFile::create(&target).unwrap();
        abandoned.file().write_all(b"partial").unwrap();
        drop(abandoned);
        let entries: Vec<_> = std::fs::read_dir(&dir.0).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1, "dropped temp file removed, only the target remains");
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_mode_applies_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let target = dir.0.join("secret.json");
        atomic_write_mode(&target, b"secret", 0o600).unwrap();
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn resolve_temp_dir_prefers_ultron_tmpdir_then_non_system_tmpdir_then_agent_tmp() {
        let map = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect();
            move |key: &str| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
        };
        assert_eq!(
            resolve_temp_dir(&map(&[
                ("ULTRON_TMPDIR", "/var/ultron-tmp/"),
                ("TMPDIR", "/custom"),
                ("HOME", "/home/u")
            ])),
            Some(PathBuf::from("/var/ultron-tmp"))
        );
        assert_eq!(
            resolve_temp_dir(&map(&[("TMPDIR", "/custom/tmp/"), ("HOME", "/home/u")])),
            Some(PathBuf::from("/custom/tmp"))
        );
        assert_eq!(
            resolve_temp_dir(&map(&[("TMPDIR", "/tmp/"), ("HOME", "/home/u")])),
            Some(PathBuf::from("/home/u/.ultron/agent/tmp"))
        );
        assert_eq!(
            resolve_temp_dir(&map(&[
                ("HOME", "/home/u"),
                ("ULTRON_CODING_AGENT_DIR", "~/custom-agent")
            ])),
            Some(PathBuf::from("/home/u/custom-agent/tmp"))
        );
        assert_eq!(
            resolve_temp_dir(&map(&[("TMPDIR", "/tmp/"), ("XDG_CACHE_HOME", "/c")])),
            Some(PathBuf::from("/c/ultron/tmp"))
        );
    }

    #[test]
    fn resolve_temp_dir_ignores_any_tmpdir_under_tmp() {
        let with = |tmpdir: &'static str| {
            resolve_temp_dir(&move |key| match key {
                "TMPDIR" => Some(tmpdir.to_string()),
                "HOME" => Some("/home/u".to_string()),
                _ => None,
            })
        };
        let agent_tmp = Some(PathBuf::from("/home/u/.ultron/agent/tmp"));
        for tmpdir in [
            "/tmp",
            "/tmp/",
            "/tmp/x",
            "/tmp/user/1000",
            "/tmp//x/",
            "/tmp/./x",
            "/tmp/../tmp/x",
        ] {
            assert_eq!(
                with(tmpdir),
                agent_tmp,
                "TMPDIR={tmpdir} is on the /tmp tmpfs (libpam-tmpdir sets /tmp/user/<uid>)"
            );
        }
        assert_eq!(
            with("/tmpfoo"),
            Some(PathBuf::from("/tmpfoo")),
            "only /tmp and below are refused"
        );
        assert_eq!(with("/var/scratch/"), Some(PathBuf::from("/var/scratch")));
        assert_eq!(
            resolve_temp_dir(&|key| (key == "ULTRON_TMPDIR").then(|| "/tmp/x".to_string())),
            Some(PathBuf::from("/tmp/x")),
            "ULTRON_TMPDIR is an explicit override, honored as given"
        );
    }

    #[test]
    fn resolve_temp_dir_never_falls_back_to_tmp() {
        assert_eq!(
            resolve_temp_dir(&|key| (key == "TMPDIR").then(|| "/tmp".to_string())),
            None
        );
    }
}
