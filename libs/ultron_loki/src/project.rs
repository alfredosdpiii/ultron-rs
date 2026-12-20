//! Project Python interpreter discovery (`find_project_python`).

use std::path::Path;
use proc_shim::command::{Command, Stdio};

pub const LOKI_PROJECT_PYTHON_ENV: &str = "ULTRON_LOKI_PROJECT_PYTHON";

pub const ENVIRONMENT_PROBE: &str = concat!(
    "import os, sys\n",
    "print(sys.executable)\n",
    "base = getattr(sys, 'base_prefix', sys.prefix)\n",
    "conda = os.path.isdir(os.path.join(sys.prefix, 'conda-meta'))\n",
    "print(int(base != sys.prefix or hasattr(sys, 'real_prefix') or conda))"
);

pub const PROBE_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "PYENV_ROOT",
    "PYENV_VERSION",
    "PYTHONHOME",
    "PYTHONPATH",
    "UV_PROJECT_ENVIRONMENT",
    "LANG",
    "LC_ALL",
];

pub fn find_project_python(cwd: &Path, var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let lookup = |key: &str| {
        var(key)
            .map(|val| val.trim().to_string())
            .filter(|val| !val.is_empty())
    };

    if let Some(named) = lookup(LOKI_PROJECT_PYTHON_ENV) {
        return Some(named);
    }
    if lookup("LOKI_PYTHON").is_some() {
        return None;
    }

    let env: Vec<(String, String)> = PROBE_ENV
        .iter()
        .filter_map(|name| Some(((*name).to_string(), var(name)?)))
        .collect();

    probe_environment(cwd, &env).or_else(|| venv_python(cwd))
}

fn probe_environment(cwd: &Path, env: &[(String, String)]) -> Option<String> {
    let path = env.iter().find(|(key, _)| key == "PATH")?.1.as_str();

    for command in ["python", "python3"] {
        let Some(executable) = crate::compat::which_in(command, path) else {
            continue;
        };
        let Some(stdout) = run_probe(&executable, cwd, env) else {
            continue;
        };
        let mut lines = stdout.trim().lines();
        let found = lines.next().unwrap_or_default().trim_end_matches('\r');
        let in_env = lines.next().unwrap_or_default().trim_end_matches('\r');
        if !found.is_empty() && Path::new(found).is_absolute() && in_env == "1" {
            return Some(found.to_string());
        }
        return None;
    }

    None
}

fn venv_python(cwd: &Path) -> Option<String> {
    const DIRS: [&str; 2] = [".venv", "venv"];
    const BINS: [&str; 3] = ["bin/python", "bin/python3", "Scripts/python.exe"];

    for dir in DIRS {
        for rel in BINS {
            let candidate = cwd.join(dir).join(rel);
            if candidate.is_file() {
                return Some(candidate.display().to_string());
            }
        }
    }

    None
}

fn run_probe(executable: &Path, cwd: &Path, env: &[(String, String)]) -> Option<String> {
    let output = Command::new(executable)
        .args(["-c", ENVIRONMENT_PROBE])
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(key, val)| (key, val)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}
