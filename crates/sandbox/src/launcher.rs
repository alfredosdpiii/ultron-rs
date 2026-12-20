//! Running a command under the strongest isolation available: bubblewrap, then rootless
//! `unshare` namespaces, then Docker (only with a configured image), else none.
//!
//! [`Policy`] is the interactive profile: the project and session dirs writable, the home
//! read-only with credentials hidden, network on unless configured off, the environment cleared
//! to an allowlist, and the sandbox dying with its parent.

use crate::settings::{DEFAULT_ENV, Mode, Settings, expand};
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Stdio};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mechanism {
    Bwrap,
    Unshare,
    Docker,
}

impl Mechanism {
    pub const STRONGEST_FIRST: [Mechanism; 3] =
        [Mechanism::Bwrap, Mechanism::Unshare, Mechanism::Docker];

    pub fn name(self) -> &'static str {
        match self {
            Mechanism::Bwrap => "bwrap",
            Mechanism::Unshare => "unshare",
            Mechanism::Docker => "docker",
        }
    }

    pub fn parse(name: &str) -> Option<Mechanism> {
        Mechanism::STRONGEST_FIRST
            .into_iter()
            .find(|mech| mech.name() == name)
    }
}

/// What a path is on the host (not following a final symlink).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Symlink(String),
    Dir,
    File,
    Missing,
}

/// The host filesystem as the launcher sees it; tests substitute a fixed layout.
pub trait Layout {
    fn entry(&self, path: &Path) -> Entry;
    /// Whether `name` is an executable on PATH.
    fn which(&self, name: &str) -> bool;
}

/// The host filesystem, with executables looked up on [`SANDBOX_PATH`] (never this process's
/// PATH); [`PathLayout`] looks them up on a session's PATH.
pub struct RealLayout;

fn on_path(path: &str, name: &str) -> bool {
    std::env::split_paths(path).any(|dir| {
        let candidate = dir.join(name);
        std::fs::metadata(&candidate).is_ok_and(|meta| {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        })
    })
}

impl Layout for RealLayout {
    fn entry(&self, path: &Path) -> Entry {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => std::fs::read_link(path)
                .map_or(Entry::Missing, |target| {
                    Entry::Symlink(target.to_string_lossy().into_owned())
                }),
            Ok(meta) if meta.is_dir() => Entry::Dir,
            Ok(_) => Entry::File,
            Err(_) => Entry::Missing,
        }
    }

    fn which(&self, name: &str) -> bool {
        on_path(SANDBOX_PATH, name)
    }
}

/// The host filesystem, with executables looked up on `path` (a session's PATH).
pub struct PathLayout {
    pub path: String,
}

impl Layout for PathLayout {
    fn entry(&self, path: &Path) -> Entry {
        RealLayout.entry(path)
    }

    fn which(&self, name: &str) -> bool {
        on_path(&self.path, name)
    }
}

fn is_dir(layout: &dyn Layout, path: &Path) -> bool {
    match layout.entry(path) {
        Entry::Dir => true,
        Entry::Symlink(target) => {
            let base = path.parent().unwrap_or(Path::new("/"));
            let resolved = base.join(target);
            resolved != path && is_dir(layout, &resolved)
        }
        _ => false,
    }
}

fn owned(text: &str) -> String {
    text.to_owned()
}

fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub const SANDBOX_PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const SYSTEM_DIRS: &[&str] = &["/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32"];

/// Returns the first mechanism, strongest first, that is installed (Docker also needs an image)
/// and whose probe works; `only` restricts the search to one.
pub fn detect(
    image: Option<&str>,
    only: Option<Mechanism>,
    which: impl Fn(&str) -> bool,
    mut works: impl FnMut(Mechanism) -> bool,
) -> Option<Mechanism> {
    Mechanism::STRONGEST_FIRST.into_iter().find(|&mechanism| {
        if only.is_some_and(|only| only != mechanism)
            || !which(mechanism.name())
            || (mechanism == Mechanism::Docker && image.is_none_or(str::is_empty))
        {
            return false;
        }
        works(mechanism)
    })
}

const INTERACTIVE_SYSTEM_EXTRA: &[&str] = &["/opt", "/nix"];
const INTERACTIVE_UNSHARE_SCRIPT: &str = r#"set -e
PATH=/usr/bin:/bin:/usr/sbin:/sbin:$PATH
uid=$1; gid=$2; home=$3; cwd=$4; tmp=$5; shift 5
stage=/mnt
mount -t tmpfs -o mode=700 tmpfs "$stage"
: > "$stage/w"; : > "$stage/r"
n=$1; shift; i=0
while [ "$i" -lt "$n" ]; do
  mkdir "$stage/w$i"; mount --rbind "$1" "$stage/w$i"
  printf '%s\n' "$1" >> "$stage/w"; shift; i=$((i+1))
done
n=$1; shift; i=0
while [ "$i" -lt "$n" ]; do
  mkdir "$stage/r$i"; mount --rbind "$1" "$stage/r$i"
  printf '%s\n' "$1" >> "$stage/r"; shift; i=$((i+1))
done
if [ -n "$tmp" ]; then mkdir "$stage/t"; mount --rbind "$tmp" "$stage/t"; fi
for root in /home "$home"; do
  if [ -d "$root" ]; then
    mount --rbind "$root" "$root"
    while read -r _ _ _ _ point _; do
      case "$point" in "$root"|"$root"/*) mount -o remount,bind,ro "$point";; esac
    done < /proc/self/mountinfo
  fi
done
for d in /tmp /var/tmp /dev/shm /run/user; do
  if [ -d "$d" ]; then mount -t tmpfs -o mode=1777 tmpfs "$d"; fi
done
if [ -n "$tmp" ]; then mount --rbind "$stage/t" /tmp; fi
i=0
while IFS= read -r p; do
  mkdir -p "$p" 2>/dev/null || true; mount --rbind "$stage/w$i" "$p"; i=$((i+1))
done < "$stage/w"
i=0
while IFS= read -r p; do
  mkdir -p "$p" 2>/dev/null || true; mount --rbind "$stage/r$i" "$p"
  mount -o remount,bind,ro "$p"; i=$((i+1))
done < "$stage/r"
n=$1; shift; i=0
while [ "$i" -lt "$n" ]; do
  if [ -d "$1" ]; then mount -t tmpfs -o mode=700 tmpfs "$1"
  elif [ -e "$1" ]; then mount --bind /dev/null "$1"; fi
  shift; i=$((i+1))
done
n=$1; shift; i=0
while [ "$i" -lt "$n" ]; do
  mkdir -p "$2" 2>/dev/null || true; mount --rbind "$stage/$1" "$2"
  case "$1" in r*) mount -o remount,bind,ro "$2";; esac
  shift 2; i=$((i+1))
done
shift
umount -l "$stage"
cd "$cwd"
exec unshare --user --map-user="$uid" --map-group="$gid" -- "$@"
"#;

/// The Docker client's stdin: a pipe nobody writes, open exactly as long as the client runs.
const DOCKER_CLIENT: &str =
    r#"exec "$@" < <(exec setpriv --pdeathsig KILL -- sleep infinity)"#;
const DOCKER_CLIENT_POLLING: &str =
    r#"exec "$@" < <(while kill -0 $$ 2>/dev/null; do sleep 1; done)"#;

/// Inside the container: runs the command with no stdin while a watcher reads fd 3,
/// which `docker run -i` closes when its client exits; the watcher then kills the command.
const DOCKER_TIED: &str = concat!(
    r#"exec 3<&0; "$@" </dev/null 3<&- & c=$!; "#,
    r#"{ cat <&3 >/dev/null; kill -KILL $c 2>/dev/null; } & w=$!; "#,
    r#"exec 3<&-; wait $c; s=$?; kill $w 2>/dev/null; exit $s"#,
);

/// Writable (`true`) and readable (`false`) paths strictly inside a hidden one, with their index
/// in their list: mounted again after the hidden ones so the most specific rule wins.
fn nested<'a>(
    writable: &[&'a PathBuf],
    readable: &[&'a PathBuf],
    hidden: &[&PathBuf],
) -> Vec<(bool, usize, &'a PathBuf)> {
    let inside = |path: &PathBuf| hidden.iter().any(|root| path != *root && path.starts_with(root));
    let tagged = |list: &[&'a PathBuf], is_writable: bool| -> Vec<(bool, usize, &'a PathBuf)> {
        list.iter()
            .enumerate()
            .filter(|(_, path)| inside(path))
            .map(|(index, path)| (is_writable, index, *path))
            .collect()
    };
    let mut out = tagged(readable, false);
    out.extend(tagged(writable, true));
    out.sort_by_key(|(_, _, path)| path.components().count());
    out
}

/// The interactive isolation of one session: what is writable, readable, hidden, and visible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    pub cwd: PathBuf,
    pub home: PathBuf,
    /// Writable inside (the project first); everything else is read-only or invisible.
    pub writable: Vec<PathBuf>,
    /// Extra read-only paths.
    pub readable: Vec<PathBuf>,
    /// Replaced by an empty directory or file (credentials).
    pub hidden: Vec<PathBuf>,
    /// Disk-backed temp dir, writable at its own path (`TMPDIR`) and bound over `/tmp`.
    pub tmp: PathBuf,
    pub network: bool,
    /// The whole environment inside.
    pub env: Vec<(String, String)>,
    pub image: Option<String>,
    pub uid: u32,
    pub gid: u32,
    /// The environment of the launcher itself (`bwrap`, `unshare`, `docker`, `setpriv`),
    /// derived from the session's environment ([`launch_env`]).
    pub launch: Vec<(String, String)>,
}

fn existing(path: PathBuf) -> Option<PathBuf> {
    std::fs::canonicalize(&path).ok()
}

impl Policy {
    /// Builds the policy for a session in `cwd`, filtering `host_env` to the allowlist and
    /// extracting its `PATH` and `DOCKER_HOST` for the launcher. Missing paths are omitted.
    pub fn new(
        settings: &Settings,
        cwd: &Path,
        home: &Path,
        extra_writable: &[PathBuf],
        tmp: Option<&Path>,
        host_env: &[(String, String)],
    ) -> Policy {
        let resolve = |list: &[String]| -> Vec<PathBuf> {
            list.iter()
                .filter_map(|entry| existing(expand(entry, home, cwd)))
                .collect()
        };
        let host_var = |key: &str| {
            host_env
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
                .or_else(|| std::env::var(key).ok())
        };

        let tmp = tmp.map_or_else(
            || {
                jsrt::fs::temp_dir_for(&host_var)
                    .join(format!("ultron-sandbox-{}", jsrt::random::random_hex(8)))
            },
            Path::to_path_buf,
        );
        let _ = jsrt::fs::ensure_temp_dir(&tmp);
        let tmp = existing(tmp.clone()).unwrap_or(tmp);

        let mut writable: Vec<PathBuf> = Vec::new();
        let candidates = std::iter::once(cwd.to_path_buf())
            .chain(extra_writable.iter().cloned())
            .chain(std::iter::once(tmp.clone()))
            .filter_map(existing)
            .chain(resolve(&settings.writable));
        for path in candidates {
            if !writable.contains(&path) {
                writable.push(path);
            }
        }

        let mut env: Vec<(String, String)> = host_env
            .iter()
            .filter(|(name, _)| {
                DEFAULT_ENV.contains(&name.as_str())
                    || name.starts_with("LC_")
                    || settings.env.contains(name)
            })
            .filter(|(name, _)| name != "TMPDIR")
            .cloned()
            .collect();
        env.push((owned("TMPDIR"), path_str(&tmp)));

        Policy {
            cwd: existing(cwd.to_path_buf()).unwrap_or_else(|| cwd.to_path_buf()),
            home: existing(home.to_path_buf()).unwrap_or_else(|| home.to_path_buf()),
            writable,
            readable: resolve(&settings.readable),
            hidden: resolve(&settings.hidden),
            tmp,
            network: settings.network,
            env,
            image: settings.image.clone(),
            uid: proc_shim::getuid(),
            gid: proc_shim::getgid(),
            launch: launch_env(host_env),
        }
    }

    /// The host filesystem with the launcher's PATH: what [`Policy::wrap`] looks executables up on.
    pub fn layout(&self) -> PathLayout {
        PathLayout {
            path: self
                .launch
                .iter()
                .find(|(name, _)| name == "PATH")
                .map_or_else(|| owned(SANDBOX_PATH), |(_, value)| value.clone()),
        }
    }

    /// Wraps `argv` as a [`Command`] started from the launcher's environment only, in `cwd`.
    pub fn command(&self, mechanism: Mechanism, argv: &[String], cwd: &Path) -> Command {
        self.spawnable(self.wrap(mechanism, &self.layout(), argv, cwd), cwd)
    }

    fn spawnable(&self, wrapped: Vec<String>, cwd: &Path) -> Command {
        let layout = self.layout();
        let program = resolve_program(&wrapped[0], &layout.path);
        let mut command = Command::new(program);
        command
            .args(&wrapped[1..])
            .env_clear()
            .envs(self.launch.iter().map(|(key, value)| (key, value)))
            .current_dir(cwd);
        command
    }

    /// Whether `path` (absolute, lexically normal) may be written: inside a writable path and not
    /// hidden, the most specific of the two winning (as the mounts do).
    pub fn may_write(&self, path: &Path) -> bool {
        let resolved = resolve_for_write(path);
        let deepest = |roots: &[PathBuf]| {
            roots
                .iter()
                .filter(|root| resolved.starts_with(root))
                .map(|root| root.components().count())
                .max()
        };
        match (deepest(&self.writable), deepest(&self.hidden)) {
            (Some(writable), Some(hidden)) => writable > hidden,
            (writable, _) => writable.is_some(),
        }
    }

    /// Wraps a process that must outlive its starter (e.g. a shell job adopted by a successor
    /// worker) in a small `sh` parent so `--die-with-parent` / `pdeathsig` stay tied to the job.
    pub fn wrap_persistent(
        &self,
        mechanism: Mechanism,
        layout: &dyn Layout,
        argv: &[String],
        cwd: &Path,
    ) -> Vec<String> {
        [
            owned("sh"),
            owned("-c"),
            owned(r#""$@"; exit $?"#),
            owned("ultron-job"),
        ]
        .into_iter()
        .chain(self.wrap(mechanism, layout, argv, cwd))
        .collect()
    }

    pub fn wrap(
        &self,
        mechanism: Mechanism,
        layout: &dyn Layout,
        argv: &[String],
        cwd: &Path,
    ) -> Vec<String> {
        let exists = |path: &PathBuf| layout.entry(path) != Entry::Missing;
        let writable: Vec<&PathBuf> = self.writable.iter().filter(|path| exists(path)).collect();
        let readable: Vec<&PathBuf> = self.readable.iter().filter(|path| exists(path)).collect();
        let hidden: Vec<&PathBuf> = self.hidden.iter().filter(|path| exists(path)).collect();
        match mechanism {
            Mechanism::Bwrap => self.wrap_bwrap(layout, &writable, &readable, &hidden, argv, cwd),
            Mechanism::Unshare => {
                self.wrap_unshare(layout, &writable, &readable, &hidden, argv, cwd)
            }
            Mechanism::Docker => {
                self.wrap_docker(layout, &writable, &readable, &hidden, argv, cwd)
            }
        }
    }

    fn wrap_bwrap(
        &self,
        layout: &dyn Layout,
        writable: &[&PathBuf],
        readable: &[&PathBuf],
        hidden: &[&PathBuf],
        argv: &[String],
        cwd: &Path,
    ) -> Vec<String> {
        let mut out: Vec<String> = vec![owned("bwrap"), owned("--unshare-all")];
        if self.network {
            out.push(owned("--share-net"));
        }
        out.extend(
            [
                "--die-with-parent",
                "--new-session",
                "--cap-drop",
                "ALL",
                "--clearenv",
            ]
            .map(owned),
        );
        for (name, value) in &self.env {
            out.extend([owned("--setenv"), name.clone(), value.clone()]);
        }

        self.push_bwrap_system_mounts(&mut out, layout);
        self.push_bwrap_user_mounts(&mut out, layout, writable, readable, hidden);
        out.extend([owned("--chdir"), path_str(cwd), owned("--")]);
        out.extend(argv.iter().cloned());
        out
    }

    fn push_bwrap_system_mounts(&self, out: &mut Vec<String>, layout: &dyn Layout) {
        for dir in SYSTEM_DIRS.iter().chain(INTERACTIVE_SYSTEM_EXTRA) {
            let path = Path::new(dir);
            if let Entry::Symlink(target) = layout.entry(path) {
                out.extend([owned("--symlink"), target, owned(dir)]);
            } else if is_dir(layout, path) {
                out.extend([owned("--ro-bind"), owned(dir), owned(dir)]);
            }
        }
        out.extend(["--ro-bind", "/etc", "/etc"].map(owned));
        if self.network {
            out.extend(["--ro-bind-try", "/run/systemd/resolve", "/run/systemd/resolve"].map(owned));
        }
        out.extend(["--proc", "/proc", "--dev", "/dev"].map(owned));
        out.extend([owned("--bind"), path_str(&self.tmp), owned("/tmp")]);
    }

    fn push_bwrap_user_mounts(
        &self,
        out: &mut Vec<String>,
        layout: &dyn Layout,
        writable: &[&PathBuf],
        readable: &[&PathBuf],
        hidden: &[&PathBuf],
    ) {
        if is_dir(layout, &self.home) {
            out.extend([owned("--ro-bind"), path_str(&self.home), path_str(&self.home)]);
        }
        for path in readable {
            out.extend([owned("--ro-bind"), path_str(path), path_str(path)]);
        }
        for path in writable {
            out.extend([owned("--bind"), path_str(path), path_str(path)]);
        }
        for path in hidden {
            if is_dir(layout, path) {
                out.extend([owned("--tmpfs"), path_str(path)]);
            } else {
                out.extend([owned("--ro-bind"), owned("/dev/null"), path_str(path)]);
            }
        }
        for (is_writable, _, path) in nested(writable, readable, hidden) {
            let flag = if is_writable { "--bind" } else { "--ro-bind" };
            out.extend([owned(flag), path_str(path), path_str(path)]);
        }
    }

    fn wrap_unshare(
        &self,
        layout: &dyn Layout,
        writable: &[&PathBuf],
        readable: &[&PathBuf],
        hidden: &[&PathBuf],
        argv: &[String],
        cwd: &Path,
    ) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if layout.which("setpriv") {
            out.extend(["setpriv", "--pdeathsig", "KILL", "--"].map(owned));
        }
        out.extend(["unshare", "--user", "--map-root-user", "--mount"].map(owned));
        if !self.network {
            out.push(owned("--net"));
        }
        out.extend(["--pid", "--fork", "--ipc", "--uts", "--kill-child", "env", "-i"].map(owned));
        let env_pairs = self
            .env
            .iter()
            .map(|(name, value)| format!("{name}={value}"));
        out.extend(env_pairs);

        out.extend([
            owned("sh"),
            owned("-c"),
            owned(INTERACTIVE_UNSHARE_SCRIPT),
            owned("sandbox"),
        ]);
        out.extend([
            self.uid.to_string(),
            self.gid.to_string(),
            path_str(&self.home),
            path_str(cwd),
            path_str(&self.tmp),
        ]);

        for list in [writable, readable, hidden] {
            out.push(list.len().to_string());
            out.extend(list.iter().map(|path| path_str(path)));
        }
        let nested_entries = nested(writable, readable, hidden);
        out.push(nested_entries.len().to_string());
        for (is_writable, index, path) in nested_entries {
            let prefix = if is_writable { "w" } else { "r" };
            out.extend([format!("{prefix}{index}"), path_str(path)]);
        }
        out.push(owned("--"));
        out.extend(argv.iter().cloned());
        out
    }

    fn wrap_docker(
        &self,
        layout: &dyn Layout,
        writable: &[&PathBuf],
        readable: &[&PathBuf],
        hidden: &[&PathBuf],
        argv: &[String],
        cwd: &Path,
    ) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let setpriv = layout.which("setpriv");
        if setpriv {
            out.extend(["setpriv", "--pdeathsig", "KILL", "--"].map(owned));
        }
        let client = if setpriv {
            DOCKER_CLIENT
        } else {
            DOCKER_CLIENT_POLLING
        };
        out.extend([owned("bash"), owned("-c"), owned(client), owned("ultron-docker")]);
        out.extend(["docker", "run", "--rm", "--init", "-i", "--pull", "never"].map(owned));
        if !self.network {
            out.extend([owned("--network"), owned("none")]);
        }
        out.extend(
            [
                "--cap-drop",
                "ALL",
                "--security-opt",
                "no-new-privileges",
                "--pids-limit",
                "1024",
            ]
            .map(owned),
        );
        out.extend([owned("--user"), format!("{}:{}", self.uid, self.gid)]);

        self.push_docker_mounts(&mut out, layout, writable, readable, hidden);
        out.extend([owned("-w"), path_str(cwd)]);
        out.push(self.image.clone().unwrap_or_default());
        out.extend([owned("sh"), owned("-c"), owned(DOCKER_TIED), owned("sh")]);
        out.extend([owned("env"), owned("-i")]);
        out.extend(
            self.env
                .iter()
                .map(|(name, value)| format!("{name}={value}")),
        );
        out.extend(argv.iter().cloned());
        out
    }

    fn push_docker_mounts(
        &self,
        out: &mut Vec<String>,
        layout: &dyn Layout,
        writable: &[&PathBuf],
        readable: &[&PathBuf],
        hidden: &[&PathBuf],
    ) {
        out.extend([owned("-v"), format!("{}:/tmp:rw", path_str(&self.tmp))]);
        if is_dir(layout, &self.home) {
            out.extend([owned("-v"), format!("{0}:{0}:ro", path_str(&self.home))]);
        }
        for path in readable {
            out.extend([owned("-v"), format!("{0}:{0}:ro", path_str(path))]);
        }
        for path in writable {
            out.extend([owned("-v"), format!("{0}:{0}:rw", path_str(path))]);
        }
        for path in hidden {
            if is_dir(layout, path) {
                out.extend([owned("--tmpfs"), path_str(path)]);
            } else {
                out.extend([owned("-v"), format!("/dev/null:{}:ro", path_str(path))]);
            }
        }
    }

    pub fn describe(&self, mechanism: Option<Mechanism>) -> String {
        let network = if self.network { "network on" } else { "no network" };
        let image = self.image.as_deref().unwrap_or_default();
        match mechanism {
            Some(Mechanism::Bwrap) => describe_bwrap(network),
            Some(Mechanism::Unshare) => describe_unshare(network),
            Some(Mechanism::Docker) => describe_docker(image, network),
            None => owned("none: commands run without isolation"),
        }
    }
}

fn describe_bwrap(network: &str) -> String {
    format!(
        concat!(
            "bubblewrap: new user, mount, pid, ipc, uts and cgroup namespaces, {network}; ",
            "an empty root with the system directories and /etc read-only, the home ",
            "read-only with credentials hidden, the project and session directories ",
            "writable, /tmp bound to the session temp dir; all capabilities dropped; ",
            "environment cleared to an allowlist; dies with its parent"
        ),
        network = network,
    )
}

fn describe_unshare(network: &str) -> String {
    format!(
        concat!(
            "unshare: new user, mount, pid, ipc and uts namespaces, {network}; /home and ",
            "the home read-only with credentials hidden, the project and session ",
            "directories writable, /tmp bound to the session temp dir, private /var/tmp, ",
            "/dev/shm and /run/user; capabilities dropped; environment cleared to an ",
            "allowlist; dies with its parent"
        ),
        network = network,
    )
}

fn describe_docker(image: &str, network: &str) -> String {
    format!(
        concat!(
            "docker ({image}): {network}, all capabilities dropped, no new privileges, ",
            "the home read-only with credentials hidden, the project and session ",
            "directories writable; environment cleared to an allowlist; dies with its ",
            "parent"
        ),
        image = image,
        network = network,
    )
}

/// The real location a write to `path` would reach: the nearest existing ancestor with symlinks
/// resolved, plus the rest. A symlink inside the project pointing outside therefore counts as
/// outside.
pub fn resolve_for_write(path: &Path) -> PathBuf {
    let path = jsrt::path::absolute(path);
    let mut existing = path.as_path();
    let mut rest: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            let mut out = real;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path,
        }
    }
}

/// The environment of the launcher itself (`bwrap`, `unshare`, `docker`) from a session's
/// environment `env`: its `PATH` (else [`SANDBOX_PATH`]) and `DOCKER_HOST`, nothing else.
pub fn launch_env(env: &[(String, String)]) -> Vec<(String, String)> {
    let var = |name: &str| {
        env.iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let mut out = vec![(
        owned("PATH"),
        var("PATH").unwrap_or_else(|| owned(SANDBOX_PATH)),
    )];
    if let Some(host) = var("DOCKER_HOST") {
        out.push((owned("DOCKER_HOST"), host));
    }
    out
}

/// Resolves `program` on `path` so spawning does not search this process's PATH;
/// an explicit path or a name found nowhere stays unchanged.
pub fn resolve_program(program: &str, path: &str) -> PathBuf {
    if program.contains('/') {
        return PathBuf::from(program);
    }
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|meta| {
                use std::os::unix::fs::PermissionsExt;
                meta.is_file() && meta.permissions().mode() & 0o111 != 0
            })
        })
        .unwrap_or_else(|| PathBuf::from(program))
}

/// A session's launcher: the mode, the policy, and the mechanism found on first use.
pub struct Launcher {
    pub mode: Mode,
    pub policy: Policy,
    mechanism: OnceLock<Option<Mechanism>>,
}

impl Launcher {
    pub fn new(mode: Mode, policy: Policy) -> Self {
        Launcher {
            mode,
            policy,
            mechanism: OnceLock::new(),
        }
    }

    /// Uses `mechanism` instead of detecting one (tests, `doctor --mechanism`).
    pub fn with_mechanism(self, mechanism: Option<Mechanism>) -> Self {
        let _ = self.mechanism.set(mechanism);
        self
    }

    /// The mechanism in use: `None` when off, or when nothing works here.
    pub fn mechanism(&self) -> Option<Mechanism> {
        if self.mode == Mode::Off {
            return None;
        }
        *self.mechanism.get_or_init(|| {
            let layout = self.policy.layout();
            detect(
                self.policy.image.as_deref(),
                None,
                |name| layout.which(name),
                |mechanism| self.probe(mechanism),
            )
        })
    }

    /// Whether `true` runs under `mechanism` here.
    pub fn probe(&self, mechanism: Mechanism) -> bool {
        let mut command = self.policy.command(mechanism, &[owned("true")], &self.policy.cwd);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.status().is_ok_and(|status| status.success())
    }

    /// Builds the process running `argv` in `cwd`: isolated when a mechanism is in use, plain when
    /// off or (`auto`) when nothing works, refused when `required` and nothing works.
    pub fn command(&self, argv: &[String], cwd: &Path) -> Result<Command, String> {
        let Some(mechanism) = self.mechanism() else {
            if self.mode == Mode::Required {
                return Err(owned(concat!(
                    "sandbox.mode is required but no sandbox works here (install bubblewrap, ",
                    "allow unprivileged user namespaces, or set sandbox.image for Docker)"
                )));
            }
            let mut command = Command::new(&argv[0]);
            command.args(&argv[1..]).current_dir(cwd);
            return Ok(command);
        };
        Ok(self.policy.command(mechanism, argv, cwd))
    }

    /// [`Launcher::command`] for a process that outlives its starter ([`Policy::wrap_persistent`]).
    pub fn command_persistent(&self, argv: &[String], cwd: &Path) -> Result<Command, String> {
        let Some(mechanism) = self.mechanism() else {
            return self.command(argv, cwd);
        };
        let wrapped = self
            .policy
            .wrap_persistent(mechanism, &self.policy.layout(), argv, cwd);
        Ok(self.policy.spawnable(wrapped, cwd))
    }

    /// Describes which isolation is in use, for status lines and `doctor`.
    pub fn describe(&self) -> String {
        match (self.mode, self.mechanism()) {
            (Mode::Off, _) => owned("off: commands run without isolation"),
            (_, mechanism) => self.policy.describe(mechanism),
        }
    }
}
