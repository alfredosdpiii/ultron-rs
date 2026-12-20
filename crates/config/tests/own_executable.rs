//! `config::paths::own_executable`: a process whose binary was replaced on disk
//! still spawns its own image via `/proc/<pid>/exe`.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use config::paths::{own_executable, running_image};

const ROLE: &str = "OWN_EXECUTABLE_TEST_ROLE";
const TEST_NAME: &str = "own_executable_survives_file_replace";

#[test]
fn own_executable_falls_back_to_image() {
    let deleted = PathBuf::from("/opt/u/ultron (deleted)");
    let image = PathBuf::from("/proc/7/exe");
    let installed = PathBuf::from("/opt/u/ultron");
    assert_eq!(
        running_image(deleted.clone(), image.clone(), &|path: &Path| path == image),
        image
    );
    assert_eq!(
        running_image(installed.clone(), image.clone(), &|path: &Path| {
            path == installed || path == image
        }),
        installed
    );
    assert_eq!(
        running_image(deleted.clone(), image, &|_: &Path| false),
        deleted
    );
}

#[test]
fn own_executable_survives_file_replace() {
    match std::env::var(ROLE).as_deref() {
        Ok("probe") => {
            println!("probe-ran");
            return;
        }
        Ok("replaced") => {
            let path = std::env::current_exe().unwrap();
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, "#!/bin/sh\nexit 3\n").unwrap();
            let stale = std::env::current_exe().unwrap();
            assert!(
                stale.display().to_string().ends_with(" (deleted)"),
                "{}",
                stale.display()
            );
            let exe = own_executable().unwrap();
            assert_eq!(exe, PathBuf::from(format!("/proc/{}/exe", std::process::id())));
            let out = Command::new(&exe)
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(ROLE, "probe")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(
                String::from_utf8_lossy(&out.stdout).contains("probe-ran"),
                "{out:?}"
            );
            println!("replaced-ok");
            return;
        }
        _ => {}
    }
    let tmp = common::TempDir::new("own-exe");
    let copy = tmp.path().join("ultron");
    std::fs::copy(std::env::current_exe().unwrap(), &copy).unwrap();
    let out = Command::new(&copy)
        .args(["--exact", TEST_NAME, "--nocapture"])
        .env(ROLE, "replaced")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("replaced-ok"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
