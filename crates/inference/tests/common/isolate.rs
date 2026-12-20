//! Sealed process environment for tests touching `claude-subscription`, ensuring no test can
//! reach a real `claude` CLI, login, or API key.

#![allow(dead_code, reason = "shared test helper used across integration test binaries")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Once;

pub const SEALED: &str = "ULTRON_TEST_SEALED_ROOT";
pub const SENTINEL_EXIT: i32 = 97;

const KEEP: &[&str] = &[
    kernel::env::PYTHON_ENV,
    "RUST_BACKTRACE",
    "RUST_LIB_BACKTRACE",
    "RUST_TEST_THREADS",
    "RUST_MIN_STACK",
    "LANG",
    "LC_ALL",
    "TERM",
    "NO_COLOR",
];

const XDG: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_STATE_HOME",
    "XDG_RUNTIME_DIR",
];

fn private_dir(path: &Path) -> PathBuf {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .unwrap();
    path.to_path_buf()
}

fn sealed_env(root: &Path) -> Vec<(String, String)> {
    let bin = private_dir(&root.join("bin"));
    let sentinel = bin.join("claude");
    std::fs::write(
        &sentinel,
        format!(
            "#!/bin/sh\necho 'sealed test environment: no real claude here' >&2\nexit {SENTINEL_EXIT}\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&sentinel, std::fs::Permissions::from_mode(0o755)).unwrap();

    let make_dir = |name: &str| private_dir(&root.join(name)).display().to_string();
    let mut env = vec![
        (SEALED.to_string(), root.display().to_string()),
        ("PATH".to_string(), format!("{}:/usr/bin:/bin", bin.display())),
        ("HOME".to_string(), make_dir("home")),
        ("CLAUDE_CONFIG_DIR".to_string(), make_dir("claude-config")),
        ("ULTRON_TMPDIR".to_string(), make_dir("tmp")),
        (config::paths::ENV_AGENT_DIR.to_string(), make_dir("agent")),
        (config::paths::ENV_SERVER_DIR.to_string(), make_dir("server")),
    ];
    for name in XDG {
        env.push((name.to_string(), make_dir(&name.to_lowercase())));
    }
    for name in KEEP {
        if let Ok(value) = std::env::var(name) {
            env.push((name.to_string(), value));
        }
    }
    env
}

/// Re-executes this test binary once under a sealed environment, or verifies the seal inside it.
pub fn seal() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        if std::env::var_os(SEALED).is_some() {
            assert_sealed();
            return;
        }
        let root = std::env::temp_dir().join(format!("ultron-sealed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let env = sealed_env(&private_dir(&root));

        let status = Command::new(std::env::current_exe().unwrap())
            .args(std::env::args_os().skip(1))
            .env_clear()
            .envs(env)
            .status()
            .expect("the sealed test binary starts");
        let _ = std::fs::remove_dir_all(&root);
        std::process::exit(status.code().unwrap_or(101));
    });
}

fn assert_sealed() {
    let root = PathBuf::from(std::env::var(SEALED).unwrap());
    let path = std::env::var("PATH").unwrap();
    assert_eq!(path, format!("{}:/usr/bin:/bin", root.join("bin").display()));

    let checked = [
        "HOME",
        "CLAUDE_CONFIG_DIR",
        "ULTRON_TMPDIR",
        config::paths::ENV_AGENT_DIR,
        config::paths::ENV_SERVER_DIR,
    ];
    for name in checked.iter().chain(XDG) {
        assert!(
            Path::new(&std::env::var(name).unwrap()).starts_with(&root),
            "{name}"
        );
    }

    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        assert!(
            !name.starts_with("ANTHROPIC_")
                && !name.starts_with("CLAUDE_CODE_")
                && name != ai::claude_subscription::process::COMMAND_ENV
                && name != ai::claude_code_cli::CLAUDE_CODE_BIN_ENV,
            "{name} leaked into the sealed environment"
        );
    }

    let env: ai::claude_subscription::Env = std::env::vars().collect();
    let resolved = ai::claude_subscription::process::resolve_claude(None, &env)
        .expect("the sentinel resolves");
    assert_eq!(resolved, [root.join("bin/claude").display().to_string()]);
}
