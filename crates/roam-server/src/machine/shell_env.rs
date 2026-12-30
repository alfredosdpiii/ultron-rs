use super::protocol::MachineError;
use roam_core::machine::shell_quote_posix;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::{Duration, UNIX_EPOCH};

pub const STARTUP_DOTFILES: &[&str] = &[".zshenv", ".zprofile", ".zshrc", ".bash_profile", ".bashrc", ".profile"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct DotfileFingerprint {
    exists: bool,
    ino: u64,
    len: u64,
    mtime_nanos: u128,
    sha256: [u8; 32],
}

/// Follows a user's login-shell environment by running the shell with a minimal environment,
/// capturing variables into a private `0o600` temp file (never stdout/stderr/logs), and
/// watching startup dotfiles including atomic replace (temp-file + rename).
#[derive(Clone)]
pub struct ShellEnvFollower {
    home_dir: PathBuf,
    shell_path: PathBuf,
    vars: Arc<RwLock<BTreeMap<String, String>>>,
    fingerprints: Arc<RwLock<BTreeMap<String, DotfileFingerprint>>>,
}

impl ShellEnvFollower {
    pub fn new(home_dir: PathBuf, shell_path: Option<PathBuf>) -> Result<Self, MachineError> {
        let shell = shell_path.unwrap_or_else(default_login_shell);
        let follower = Self {
            home_dir,
            shell_path: shell,
            vars: Arc::new(RwLock::new(BTreeMap::new())),
            fingerprints: Arc::new(RwLock::new(BTreeMap::new())),
        };
        follower.refresh_now()?;
        Ok(follower)
    }

    pub fn snapshot(&self) -> BTreeMap<String, String> {
        let _ = self.refresh_if_changed();
        self.vars.read().map_or_else(|_| BTreeMap::new(), |guard| guard.clone())
    }

    pub fn refresh_if_changed(&self) -> Result<bool, MachineError> {
        let current = fingerprint_dotfiles(&self.home_dir);
        let changed = self.fingerprints.read().map_or(true, |prev| *prev != current);
        if !changed {
            return Ok(false);
        }
        self.refresh_with_fingerprints(current)?;
        Ok(true)
    }

    pub fn refresh_now(&self) -> Result<(), MachineError> {
        let current = fingerprint_dotfiles(&self.home_dir);
        self.refresh_with_fingerprints(current)
    }

    /// Spawns a background watcher task that polls startup dotfiles (catching atomic replacement).
    pub fn spawn_watcher(&self, poll_interval: Duration) -> tokio::task::JoinHandle<()> {
        let follower = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(poll_interval);
            loop {
                ticker.tick().await;
                let _ = follower.refresh_if_changed();
            }
        })
    }

    fn refresh_with_fingerprints(&self, fp: BTreeMap<String, DotfileFingerprint>) -> Result<(), MachineError> {
        let captured = capture_login_shell_env(&self.home_dir, &self.shell_path)?;
        if let Ok(mut guard) = self.vars.write() {
            *guard = captured;
        }
        if let Ok(mut guard) = self.fingerprints.write() {
            *guard = fp;
        }
        Ok(())
    }
}

fn default_login_shell() -> PathBuf {
    PathBuf::from("/bin/sh")
}

fn fingerprint_dotfiles(home_dir: &Path) -> BTreeMap<String, DotfileFingerprint> {
    let mut out = BTreeMap::new();
    for name in STARTUP_DOTFILES {
        let path = home_dir.join(name);
        out.insert((*name).to_owned(), fingerprint_one(&path));
    }
    out
}

fn fingerprint_one(path: &Path) -> DotfileFingerprint {
    let Ok(meta) = fs::metadata(path) else {
        return DotfileFingerprint {
            exists: false,
            ino: 0,
            len: 0,
            mtime_nanos: 0,
            sha256: [0u8; 32],
        };
    };
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        meta.ino()
    };
    #[cfg(not(unix))]
    let ino = 0u64;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let bytes = fs::read(path).unwrap_or_default();
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    DotfileFingerprint {
        exists: true,
        ino,
        len: meta.len(),
        mtime_nanos,
        sha256: digest,
    }
}

/// Runs the login shell with a clean minimal environment and writes `env -0` to a private `0o600`
/// file inside a private `tempfile::TempDir` (never stdout/stderr/logs).
pub fn capture_login_shell_env(home_dir: &Path, shell_path: &Path) -> Result<BTreeMap<String, String>, MachineError> {
    let temp_dir = tempfile::Builder::new()
        .prefix(".roam-shell-env-")
        .tempdir_in(home_dir)
        .map_err(|err| MachineError::Io {
            message: format!("create shell-env temp dir failed: {err}"),
        })?;
    let out_file = temp_dir.path().join("env.bin");
    create_private_0600(&out_file)?;

    let quoted_out = shell_quote_posix(&out_file.to_string_lossy());
    let script = build_capture_script(&quoted_out);

    let minimal_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_owned());
    let minimal_user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());

    let mut cmd = std::process::Command::new(shell_path);
    cmd.arg("-l")
        .arg("-c")
        .arg(&script)
        .env_clear()
        .env("HOME", home_dir)
        .env("USER", &minimal_user)
        .env("PATH", &minimal_path)
        .env("TERM", "xterm-256color")
        .current_dir(home_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let status = cmd.status().map_err(|err| MachineError::Io {
        message: format!("login shell `{}` failed to start: {err}", shell_path.display()),
    })?;
    if !status.success() {
        return Err(MachineError::Io {
            message: format!("login shell exited with status {status}"),
        });
    }

    let raw = fs::read(&out_file).map_err(|err| MachineError::Io {
        message: format!("read private shell-env capture failed: {err}"),
    })?;
    Ok(parse_nul_env(&raw))
}

fn create_private_0600(path: &Path) -> Result<(), MachineError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|err| MachineError::Io {
        message: format!("create private 0600 env file failed: {err}"),
    })?;
    Ok(())
}

fn build_capture_script(quoted_out: &str) -> String {
    // Source common startup files if the shell is POSIX `/bin/sh` which only reads `.profile`.
    format!(
        "for f in \"$HOME/.zshenv\" \"$HOME/.zprofile\" \"$HOME/.zshrc\" \"$HOME/.bash_profile\" \"$HOME/.bashrc\" \"$HOME/.profile\"; do \
            if [ -f \"$f\" ]; then . \"$f\" >/dev/null 2>&1 || true; fi; \
         done; \
         env -0 > {quoted_out}"
    )
}

fn parse_nul_env(raw: &[u8]) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for entry in raw.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(entry);
        if let Some((key, val)) = text.split_once('=')
            && !key.is_empty()
        {
            vars.insert(key.to_owned(), val.to_owned());
        }
    }
    vars
}
