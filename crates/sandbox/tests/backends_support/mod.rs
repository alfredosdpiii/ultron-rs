//! Which sandbox backends the process tests can run on this machine.
//!
//! A backend that is not installed, not permitted, or (Docker) has no local image is skipped
//! with a `SKIPPED` line naming it and the reason. A gate that must exercise a backend names it
//! in `ULTRON_SANDBOX_TEST_REQUIRE` (comma-separated, e.g. `bwrap,unshare,docker`): its absence
//! then fails the test instead of skipping.
//!
//! Docker is opt-in (`ULTRON_SANDBOX_TEST_DOCKER=1`, or `docker` in `ULTRON_SANDBOX_TEST_REQUIRE`)
//! and runs only on an image already present locally (never pulled).

#![allow(
    dead_code,
    reason = "shared test helper used across integration test binaries"
)]

use std::process::{Command, Stdio};
use std::sync::OnceLock;

pub const DOCKER_CANDIDATES: &[&str] = &[
    "debian:bookworm-slim",
    "debian:bookworm",
    "debian:12",
    "debian:13",
    "ubuntu:24.04",
    "ubuntu:22.04",
    "python:3.12-slim",
    "python:3.13-slim",
];

/// Probes `mechanism` with the bare tool so a launcher bug fails tests rather than skipping.
pub fn machine_runs(mechanism: &str, image: Option<&str>) -> Result<(), String> {
    let argv: Vec<&str> = match (mechanism, image) {
        ("bwrap", _) => vec![
            "bwrap",
            "--unshare-all",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "true",
        ],
        ("unshare", _) => vec![
            "unshare",
            "--user",
            "--map-root-user",
            "--mount",
            "--pid",
            "--fork",
            "true",
        ],
        ("docker", Some(image)) => vec![
            "docker",
            "run",
            "--rm",
            "--pull",
            "never",
            "--network",
            "none",
            image,
            "true",
        ],
        _ => return Err(format!("{mechanism}: nothing to probe")),
    };

    let ran = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if ran {
        Ok(())
    } else {
        Err(format!("`{}` does not run on this machine", argv.join(" ")))
    }
}

/// The mechanisms (by name) this machine runs, strongest first; others are skipped.
pub fn machine_backends() -> Vec<&'static str> {
    let mut out = Vec::new();
    for name in ["bwrap", "unshare", "docker"] {
        if name == "docker" && !docker_opted_in() {
            skip_quietly(name, "not opted in (set ULTRON_SANDBOX_TEST_DOCKER=1)");
            continue;
        }
        let image = if name == "docker" {
            match docker_image() {
                Ok(image) => Some(image),
                Err(reason) => {
                    skip(name, &reason);
                    continue;
                }
            }
        } else {
            None
        };
        match machine_runs(name, image.as_deref()) {
            Ok(()) => out.push(name),
            Err(reason) => skip(name, &reason),
        }
    }
    out
}

/// Prints that `mechanism` is skipped; panics when `ULTRON_SANDBOX_TEST_REQUIRE` names it.
pub fn skip(mechanism: &str, reason: &str) {
    let required = std::env::var("ULTRON_SANDBOX_TEST_REQUIRE").unwrap_or_default();
    if required.split(',').any(|name| name.trim() == mechanism) {
        panic!(
            "{mechanism} is required by ULTRON_SANDBOX_TEST_REQUIRE but unavailable: {reason}"
        );
    }
    println!("SKIPPED {mechanism}: {reason}");
}

fn image_present(image: &str) -> bool {
    Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}", image])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Returns the first of `candidates` that is a local image (never pulled).
pub fn local_image(candidates: &[&str]) -> Result<String, String> {
    candidates
        .iter()
        .find(|image| image_present(image))
        .map(std::string::ToString::to_string)
        .ok_or_else(|| {
            format!(
                "no local image among {} (images are never pulled), or no docker daemon",
                candidates.join(", ")
            )
        })
}

fn resolve_docker_image() -> Result<String, String> {
    if !docker_opted_in() {
        return Err("Docker not opted in (set ULTRON_SANDBOX_TEST_DOCKER=1)".into());
    }
    if let Ok(image) = std::env::var("ULTRON_SANDBOX_TEST_IMAGE")
        && !image.is_empty()
    {
        if image_present(&image) {
            return Ok(image);
        }
        return Err(format!(
            "ULTRON_SANDBOX_TEST_IMAGE={image} is not a local image (never pulled)"
        ));
    }
    local_image(DOCKER_CANDIDATES)
        .map_err(|reason| format!("{reason}; ULTRON_SANDBOX_TEST_IMAGE is not set"))
}

/// Returns the local Docker image the tests use, or why none is available.
pub fn docker_image() -> Result<String, String> {
    static IMAGE: OnceLock<Result<String, String>> = OnceLock::new();
    IMAGE.get_or_init(resolve_docker_image).clone()
}

/// Whether the run asked for Docker via env var or `ULTRON_SANDBOX_TEST_REQUIRE`.
pub fn docker_opted_in() -> bool {
    std::env::var("ULTRON_SANDBOX_TEST_DOCKER").is_ok_and(|value| value == "1")
        || std::env::var("ULTRON_SANDBOX_TEST_REQUIRE")
            .unwrap_or_default()
            .split(',')
            .any(|name| name.trim() == "docker")
}

fn skip_quietly(mechanism: &str, reason: &str) {
    println!("SKIPPED {mechanism}: {reason}");
}

/// Live (non-zombie) processes other than this one whose cmdline mentions `marker`.
pub fn processes_with(marker: &str) -> Vec<i32> {
    let own = std::process::id().cast_signed();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
        .filter(|pid| *pid != own)
        .filter(|pid| is_live_process(*pid))
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|cmdline| String::from_utf8_lossy(&cmdline).contains(marker))
        })
        .collect()
}

fn is_live_process(pid: i32) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let state = stat
        .rsplit_once(')')
        .map_or("", |(_, rest)| rest)
        .split_whitespace()
        .next();
    state.is_some_and(|state| state != "Z")
}

/// Waits until no process mentions `marker` (120 s hang guard).
pub fn wait_until_gone(what: &str, marker: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    loop {
        let left = processes_with(marker);
        if left.is_empty() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}: processes outlived their stop: {left:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A loop that rewrites `tick` every 50 ms for as long as it lives, tagged with `marker`.
pub fn tick_loop(marker: &str) -> String {
    format!("while :; do date +%s%N > tick; sleep 0.05; done # {marker}")
}
