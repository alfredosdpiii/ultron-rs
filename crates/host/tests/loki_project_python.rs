//! The project's interpreter reaches the post-write engine (`LOKI_PYTHON`).

use crate::common::{install_executable, tempdir};
use host::file_hooks::{CellChanges, FileWriteGuard};
use host::loki_guard::{LokiGuard, LokiMode};
use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn fake_python(dir: &Path, missing: &str) -> String {
    let path = dir.join(format!("python-{}", missing.len()));
    let script = format!("#!/bin/sh\n: > '{}.ran'\necho '{missing}'\n", path.display());
    install_executable(&path, &script);
    path.display().to_string()
}

fn report(python: &str) -> String {
    let dir = tempdir();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(root.join("app")).unwrap();
    git(&root, &["init", "-q"]);
    std::fs::create_dir_all(root.join(".loki")).unwrap();
    std::fs::write(root.join(".loki/loki.json"), "{}\n").unwrap();
    std::fs::write(root.join("app/a.py"), "").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "base"]);
    std::fs::write(root.join("app/a.py"), "import os\nimport nonexistent_pkg_q\n").unwrap();

    let guard = LokiGuard::new(&root, LokiMode::On)
        .with_post_write(true)
        .with_project_python(Some(python.to_string()));
    let changes = CellChanges {
        files: vec![root.join("app/a.py")],
        complete: true,
        ..Default::default()
    };
    let result = guard.after_cell_changes(&changes, &root, "main").unwrap();
    result.and_then(|rep| rep.message).unwrap_or_default()
}

#[test]
fn project_python_unresolved_imports() {
    let bin = tempdir();
    let missing = report(&fake_python(bin.path(), r#"["nonexistent_pkg_q"]"#));
    let found = report(&fake_python(bin.path(), "[]"));
    assert!(!found.contains("unresolved import"), "{found}");
    assert!(!missing.contains("guard error"), "{missing}");
}
