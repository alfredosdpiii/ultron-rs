//! External tool resolver with automatic installation via `mise`, `uvx`, and `npx`.

use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub binary: &'static str,
    pub mise_packages: &'static [&'static str],
    pub uvx_package: Option<&'static str>,
    pub npx_package: Option<&'static str>,
}

/// Resolved executable + leading arguments to invoke a tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand {
    pub program: String,
    pub prefix_args: Vec<String>,
}

impl ResolvedCommand {
    pub fn command(&self, extra_args: &[String], cwd: &Path) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.prefix_args)
            .args(extra_args)
            .current_dir(cwd)
            .stdin(Stdio::null());
        cmd
    }
}

pub const AST_GREP: ToolSpec = ToolSpec {
    binary: "ast-grep",
    mise_packages: &["aqua:ast-grep/ast-grep"],
    uvx_package: None,
    npx_package: Some("@ast-grep/cli"),
};

pub const KNIP: ToolSpec = ToolSpec {
    binary: "knip",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("knip"),
};

pub const RUFF: ToolSpec = ToolSpec {
    binary: "ruff",
    mise_packages: &["ruff"],
    uvx_package: Some("ruff"),
    npx_package: None,
};

pub const SKYLOS: ToolSpec = ToolSpec {
    binary: "skylos",
    mise_packages: &[],
    uvx_package: Some("skylos"),
    npx_package: None,
};

pub const CARGO_MACHETE: ToolSpec = ToolSpec {
    binary: "cargo-machete",
    mise_packages: &["cargo:cargo-machete"],
    uvx_package: None,
    npx_package: None,
};

pub const GO_DEADCODE: ToolSpec = ToolSpec {
    binary: "deadcode",
    mise_packages: &["go:golang.org/x/tools/cmd/deadcode"],
    uvx_package: None,
    npx_package: None,
};

pub const EVERYSTATE: ToolSpec = ToolSpec {
    binary: "everystate",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("everystate@0.3.1"),
};

pub const CARGO_MUTANTS: ToolSpec = ToolSpec {
    binary: "cargo-mutants",
    mise_packages: &["cargo:cargo-mutants"],
    uvx_package: None,
    npx_package: None,
};

pub const CARGO_ANNEAL: ToolSpec = ToolSpec {
    binary: "cargo-anneal",
    mise_packages: &["cargo:cargo-anneal"],
    uvx_package: None,
    npx_package: None,
};

pub const MUTMUT: ToolSpec = ToolSpec {
    binary: "mutmut",
    mise_packages: &[],
    uvx_package: Some("mutmut"),
    npx_package: None,
};

pub const STRYKER: ToolSpec = ToolSpec {
    binary: "stryker",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("@stryker-mutator/core"),
};

pub const GREMLINS: ToolSpec = ToolSpec {
    binary: "gremlins",
    mise_packages: &["go:github.com/go-gremlins/gremlins/cmd/gremlins"],
    uvx_package: None,
    npx_package: None,
};

pub const PROMPTFOO: ToolSpec = ToolSpec {
    binary: "promptfoo",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("promptfoo"),
};

pub const OASDIFF: ToolSpec = ToolSpec {
    binary: "oasdiff",
    mise_packages: &["go:github.com/tufin/oasdiff"],
    uvx_package: None,
    npx_package: None,
};

pub const TEAR: ToolSpec = ToolSpec {
    binary: "tear",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("@anomaly/tear"),
};

pub const BOMBADIL: ToolSpec = ToolSpec {
    binary: "bombadil",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("@antithesishq/bombadil"),
};

pub const QUINT: ToolSpec = ToolSpec {
    binary: "quint",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("@informalsystems/quint"),
};

pub const TLA_PY: ToolSpec = ToolSpec {
    binary: "tla-py",
    mise_packages: &[],
    uvx_package: Some("tla-python"),
    npx_package: None,
};

pub const TLA_TS: ToolSpec = ToolSpec {
    binary: "tla",
    mise_packages: &[],
    uvx_package: None,
    npx_package: Some("tla"),
};

/// Locate a globally-installed Node CLI under `~/.local/share/mise/installs/node/*/bin/<name>`.
/// Returns `(binary_path, node_bin_dir)` so callers can prepend `node_bin_dir` to `PATH`
/// and bypass stale mise shims when a different Node version is active.
pub fn find_mise_node_binary(name: &str) -> Option<(String, String)> {
    let home = std::env::var_os("HOME")?;
    let installs = Path::new(&home).join(".local/share/mise/installs/node");
    let mut dirs: Vec<_> = std::fs::read_dir(installs)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    for dir in dirs.into_iter().rev() {
        let bin_dir = dir.join("bin");
        let candidate = bin_dir.join(name);
        if candidate.is_file() {
            return Some((
                candidate.to_string_lossy().to_string(),
                bin_dir.to_string_lossy().to_string(),
            ));
        }
    }
    None
}

/// Return the full path if `name` is executable on `PATH`.
pub fn on_path(name: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

/// Resolve `spec` directly from `PATH`, or via `mise exec` / `uvx` / `npx --yes` auto-install.
pub fn resolve_tool(spec: &ToolSpec) -> Option<ResolvedCommand> {
    resolve_with(spec, on_path)
}

/// Pure resolver parameterized by `which` for deterministic unit testing.
pub fn resolve_with<F>(spec: &ToolSpec, mut which: F) -> Option<ResolvedCommand>
where
    F: FnMut(&str) -> Option<String>,
{
    if let Some(direct) = which(spec.binary) {
        return Some(ResolvedCommand {
            program: direct,
            prefix_args: Vec::new(),
        });
    }
    if !spec.mise_packages.is_empty()
        && let Some(mise) = which("mise")
    {
        let mut prefix_args = vec!["exec".to_string()];
        prefix_args.extend(spec.mise_packages.iter().map(|pkg| (*pkg).to_string()));
        prefix_args.push("--".to_string());
        prefix_args.push(spec.binary.to_string());
        return Some(ResolvedCommand {
            program: mise,
            prefix_args,
        });
    }
    if let Some(uvx_pkg) = spec.uvx_package
        && let Some(uvx) = which("uvx")
    {
        return Some(ResolvedCommand {
            program: uvx,
            prefix_args: vec!["--from".to_string(), uvx_pkg.to_string(), spec.binary.to_string()],
        });
    }
    if let Some(npx_pkg) = spec.npx_package
        && let Some(npx) = which("npx")
    {
        return Some(ResolvedCommand {
            program: npx,
            prefix_args: vec!["--yes".to_string(), npx_pkg.to_string()],
        });
    }
    None
}
