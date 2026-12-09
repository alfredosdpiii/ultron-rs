//! Instances (user requirement, a deliberate change from TypeScript, which shares one server directory): a plain
//! `ultron` in a directory uses its PROJECT instance, `~/.ultron/projects/<name>-<12 hex of sha256(root)>/`, where
//! the root is the git top level of the cwd, else the canonical cwd; `ultron durable` uses the global DURABLE
//! instance `~/.ultron/server`. Each instance has its own server profile and sockets, workers and session store;
//! `ULTRON_SERVER_DIR` names an instance directory directly. Auth, settings, skills, themes and models stay shared.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

use config::paths::{ENV_SERVER_DIR, LEGACY_ENV_SERVER_DIR};
/// The longest path `bind` accepts: `sockaddr_un.sun_path` holds 108 bytes on Linux, 104 on macOS and the BSDs,
/// terminator included.
const MAX_SOCKET_PATH: usize = if cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)) {
    103
} else {
    107
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A project's own instance.
    Project { root: PathBuf },
    /// The global durable instance.
    Durable,
    /// `ULTRON_SERVER_DIR`.
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instance {
    pub kind: Kind,
    pub dir: PathBuf,
}

pub fn ultron_home(home: &Path) -> PathBuf {
    home.join(".ultron")
}

/// The project root of `cwd`: `git rev-parse --show-toplevel`, else the canonical cwd.
pub fn project_root(cwd: &Path) -> PathBuf {
    let git = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    if let Ok(output) = git
        && output.status.success()
    {
        let top = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !top.is_empty() {
            return std::fs::canonicalize(&top).unwrap_or_else(|_| PathBuf::from(top));
        }
    }
    std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

fn sanitize(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() { "root".into() } else { cleaned }
}

/// `~/.ultron/projects/<sanitized basename>-<first 12 hex of sha256(root)>`.
pub fn project_dir(home: &Path, root: &Path) -> PathBuf {
    let hex = &jsrt::hash::sha256_hex(root.as_os_str().as_encoded_bytes())[..12];
    let name = root.file_name().map_or_default(|n| n.to_string_lossy().into_owned());
    ultron_home(home)
        .join("projects")
        .join(format!("{}-{hex}", sanitize(&name)))
}

/// Which instance a command uses: `ULTRON_SERVER_DIR` (or `PI_SERVER_DIR`) wins, then `durable`, then the project.
pub fn resolve(var: &dyn Fn(&str) -> Option<String>, home: &Path, cwd: &Path, durable: bool) -> Instance {
    if let Some(dir) = var(ENV_SERVER_DIR)
        .or_else(|| var(LEGACY_ENV_SERVER_DIR))
        .filter(|d| !d.is_empty())
    {
        return Instance {
            kind: Kind::Explicit,
            dir: config::paths::normalize(&cwd.join(dir)),
        };
    }
    if durable {
        return Instance {
            kind: Kind::Durable,
            dir: ultron_home(home).join("server"),
        };
    }
    let root = project_root(cwd);
    Instance {
        dir: project_dir(home, &root),
        kind: Kind::Project { root },
    }
}

impl Instance {
    /// The session store when neither `--session-dir` nor `ULTRON_CODING_AGENT_SESSION_DIR` is given: a project
    /// keeps its own; the durable and explicit instances use `<agent dir>/experimental/sessions` as TypeScript does.
    pub fn default_session_dir(&self, agent_dir: &Path) -> PathBuf {
        match self.kind {
            Kind::Project { .. } => self.dir.join("sessions"),
            _ => config::paths::AgentPaths::new(agent_dir).experimental_sessions_dir(),
        }
    }

    pub fn root(&self) -> Option<&Path> {
        match &self.kind {
            Kind::Project { root } => Some(root),
            _ => None,
        }
    }

    /// Create the directory (owner-only) and, for a project, record its root in `project.json`.
    pub fn prepare(&self) -> std::io::Result<()> {
        crate::paths::ensure_private_directory(&self.dir)?;
        if let Some(root) = self.root() {
            let record = json!({"root": root.display().to_string()});
            std::fs::write(self.dir.join("project.json"), format!("{record}\n"))?;
        }
        Ok(())
    }
}

fn socket_fits(dir: &Path) -> bool {
    dir.as_os_str().len() + 1 + protocol::sockets::LONGEST_NAME <= MAX_SOCKET_PATH
}

/// Where a server directory's sockets live: the first of the directory itself, `$XDG_RUNTIME_DIR/ultron/<hex>` and
/// `<agent dir>/run/<hex>` whose longest socket path fits in a Unix socket address (`<hex>` hashes the directory).
/// `/tmp` is a `tmpfs` shared by every user, never a fallback. When none fits this is the last candidate, and
/// [`ensure_socket_dir`] refuses it.
pub fn socket_dir(server_dir: &Path) -> PathBuf {
    socket_dir_in(server_dir, &|key| std::env::var(key).ok())
}

fn socket_dir_in(server_dir: &Path, var: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    if socket_fits(server_dir) {
        return server_dir.to_path_buf();
    }
    let hex = &jsrt::hash::sha256_hex(server_dir.as_os_str().as_encoded_bytes())[..12];
    let set = |key: &str| var(key).filter(|v| !v.is_empty());
    let runtime = set("XDG_RUNTIME_DIR").map(|runtime| PathBuf::from(runtime).join("ultron").join(hex));
    let agent = set("HOME").map(|home| config::paths::agent_dir(set, Path::new(&home)).join("run").join(hex));
    let candidates = || runtime.iter().chain(agent.iter());
    candidates()
        .find(|dir| socket_fits(dir))
        .or_else(|| candidates().last())
        .cloned()
        .unwrap_or_else(|| server_dir.to_path_buf())
}

/// Where a binary from before 1.0.3 put the sockets of a server directory too long to hold them. Only ever
/// connected to, so a server an older binary still runs is joined through an upgrade instead of getting a second
/// coordinator over the same session store.
pub fn legacy_socket_dirs(server_dir: &Path) -> Vec<PathBuf> {
    if socket_fits(server_dir) {
        return Vec::new();
    }
    let hex = &jsrt::hash::sha256_hex(server_dir.as_os_str().as_encoded_bytes())[..12];
    let user = format!("ultron-{}", rustix::process::getuid().as_raw());
    let system_temp = std::env::var_os("TMPDIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = system_temp
        .into_iter()
        .chain([PathBuf::from("/tmp")])
        .map(|t| t.join(&user).join(hex))
        .collect();
    dirs.dedup();
    dirs
}

/// [`socket_dir`], created owner-only, or an error naming the limit when no candidate fits.
pub fn ensure_socket_dir(server_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = socket_dir(server_dir);
    if !socket_fits(&dir) {
        return Err(std::io::Error::other(format!(
            "no socket directory fits the {MAX_SOCKET_PATH}-byte Unix socket path limit (tried {}): set \
             XDG_RUNTIME_DIR to a short directory",
            dir.display()
        )));
    }
    crate::paths::ensure_private_directory(&dir)?;
    Ok(dir)
}

pub fn socket_path(server_dir: &Path, server_id: &str) -> PathBuf {
    socket_dir(server_dir).join(protocol::sockets::endpoint_name(server_id))
}

/// A running server generation as its record describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Running {
    pub dir: PathBuf,
    pub kind: &'static str,
    pub root: Option<String>,
    pub pid: u32,
    pub server_id: String,
    /// The endpoint socket the generation recorded, which an older binary may have put elsewhere.
    pub socket: PathBuf,
    pub sessions: usize,
    pub session_dir: PathBuf,
}

fn read_records(dir: &Path, kind: &'static str, out: &mut Vec<Running>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut names: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    names.sort();
    for path in names {
        let name = path.file_name().map_or_default(|n| n.to_string_lossy().into_owned());
        if !(name.starts_with("generation-") && name.ends_with(".json")) {
            continue;
        }
        let Some(record) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        else {
            continue;
        };
        let pid = record["pid"].as_u64().unwrap_or(0) as u32;
        if !signals::pid_alive(pid) {
            continue;
        }
        let session_dir = PathBuf::from(record["sessionDir"].as_str().unwrap_or_default());
        let server_id = record["serverId"].as_str().unwrap_or_default().to_string();
        out.push(Running {
            dir: dir.to_path_buf(),
            kind,
            root: record["root"].as_str().map(str::to_string),
            pid,
            socket: record["socket"]
                .as_str()
                .map_or_else(|| socket_path(dir, &server_id), PathBuf::from),
            server_id,
            sessions: crate::catalog::list(&session_dir).len(),
            session_dir,
        });
    }
}

/// The running server generations recorded in the instance directory `dir`.
pub fn generations(dir: &Path) -> Vec<Running> {
    let mut out = Vec::new();
    read_records(dir, "instance", &mut out);
    out
}

/// `ultron instances`: running server generations of the durable instance and of every project instance.
pub fn running(home: &Path, explicit: Option<&Path>) -> Vec<Running> {
    let mut out = Vec::new();
    if let Some(dir) = explicit {
        read_records(dir, "explicit", &mut out);
    }
    read_records(&ultron_home(home).join("server"), "durable", &mut out);
    let mut projects: Vec<PathBuf> = std::fs::read_dir(ultron_home(home).join("projects"))
        .map_or_default(|entries| entries.flatten().map(|e| e.path()).collect());
    projects.sort();
    for dir in projects {
        read_records(&dir, "project", &mut out);
    }
    out
}

/// One line per running instance: `kind<TAB>root<TAB>pid<TAB>sessions<TAB>directory`.
pub fn render(running: &[Running]) -> String {
    let mut out = String::new();
    for r in running {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            r.kind,
            r.root.as_deref().unwrap_or("-"),
            r.pid,
            r.sessions,
            r.dir.display()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        |key| pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_string())
    }

    #[test]
    fn a_long_server_directory_puts_its_sockets_under_the_runtime_dir_and_never_tmp() {
        let long = Path::new("/home/u").join("d".repeat(MAX_SOCKET_PATH));
        let runtime = socket_dir_in(
            &long,
            &env(&[("XDG_RUNTIME_DIR", "/run/user/1000"), ("HOME", "/home/u")]),
        );
        assert!(runtime.starts_with("/run/user/1000/ultron"), "{}", runtime.display());
        assert_eq!(
            socket_dir_in(Path::new("/s"), &env(&[("XDG_RUNTIME_DIR", "/r")])),
            Path::new("/s")
        );
    }

    #[test]
    fn without_a_runtime_dir_a_long_server_directory_puts_its_sockets_under_the_agent_dir() {
        let long = Path::new("/home/u/.ultron/projects").join("d".repeat(MAX_SOCKET_PATH));
        let hex = &jsrt::hash::sha256_hex(long.as_os_str().as_encoded_bytes())[..12];
        assert_eq!(
            socket_dir_in(&long, &env(&[("HOME", "/home/u")])),
            Path::new("/home/u/.ultron/agent/run").join(hex),
            "no XDG_RUNTIME_DIR (cron, su, containers) falls back to <agent dir>/run, never /tmp"
        );
    }
}
