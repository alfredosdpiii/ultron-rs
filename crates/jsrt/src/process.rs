//! Node's names for platform, architecture, Linux signals, and `PATH` executable lookup.

use std::path::{Path, PathBuf};

/// Node's `process.platform`.
pub fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// Node's `process.arch`.
pub fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// Returns true when `path` is a regular file with any execute bit set.
pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// Finds the first executable `name` on `path`; a `name` containing `/` is checked directly.
pub fn which(name: &str, path: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let direct = PathBuf::from(name);
        return is_executable(&direct).then_some(direct);
    }

    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join(name))
        .find(|candidate| is_executable(candidate))
}

const SIGNAL_NAMES: &[&str] = &[
    "SIGHUP",
    "SIGINT",
    "SIGQUIT",
    "SIGILL",
    "SIGTRAP",
    "SIGABRT",
    "SIGBUS",
    "SIGFPE",
    "SIGKILL",
    "SIGUSR1",
    "SIGSEGV",
    "SIGUSR2",
    "SIGPIPE",
    "SIGALRM",
    "SIGTERM",
    "SIGSTKFLT",
    "SIGCHLD",
    "SIGCONT",
    "SIGSTOP",
    "SIGTSTP",
    "SIGTTIN",
    "SIGTTOU",
    "SIGURG",
    "SIGXCPU",
    "SIGXFSZ",
    "SIGVTALRM",
    "SIGPROF",
    "SIGWINCH",
    "SIGIO",
    "SIGPWR",
    "SIGSYS",
];

/// Returns Node's name for a Linux signal number, or its decimal form if unnamed.
pub fn signal_name(number: i32) -> String {
    usize::try_from(number - 1)
        .ok()
        .and_then(|index| SIGNAL_NAMES.get(index))
        .map_or_else(|| number.to_string(), |name| (*name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn signal_names() {
        assert_eq!(signal_name(3), "SIGQUIT");
        assert_eq!(signal_name(15), "SIGTERM");
        assert_eq!(signal_name(31), "SIGSYS");
        assert_eq!(signal_name(64), "64");
    }

    #[test]
    fn which_resolves_executable() {
        let root = std::env::temp_dir().join(format!("jsrt-which-{}", std::process::id()));
        let [dir_entry, plain_file, second, first] = ["a", "b", "c", "d"].map(|name| root.join(name));
        for dir in [&dir_entry, &plain_file, &second, &first] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::create_dir_all(dir_entry.join("tool")).unwrap();
        std::fs::write(plain_file.join("tool"), "").unwrap();
        for dir in [&second, &first] {
            std::fs::write(dir.join("tool"), "").unwrap();
            std::fs::set_permissions(dir.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let joined = std::env::join_paths([&dir_entry, &plain_file, &second, &first]).unwrap();
        let path_str = joined.to_str().unwrap();
        assert_eq!(which("tool", path_str), Some(second.join("tool")));
        assert_eq!(which("tool", &format!("::{path_str}")), Some(second.join("tool")));
        assert_eq!(which("tool", dir_entry.to_str().unwrap()), None);
        assert_eq!(which("tool", plain_file.to_str().unwrap()), None);
        assert_eq!(which("tool", ""), None);

        let own = first.join("tool");
        assert_eq!(which(own.to_str().unwrap(), ""), Some(own));
        assert_eq!(which(plain_file.join("tool").to_str().unwrap(), path_str), None);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
