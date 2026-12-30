mod fuzzer;

use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use ultron_acceptance::roam_oracle::ParityLedger;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

fn isolated_command(bin: &Path, cwd: &Path, iso_root: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(cwd)
        .env("HOME", iso_root.join("h"))
        .env("ULTRON_SERVER_DIR", iso_root.join("v"))
        .env("ULTRON_CODING_AGENT_DIR", iso_root.join("a"))
        .env("XDG_CONFIG_HOME", iso_root.join("c"))
        .env("XDG_DATA_HOME", iso_root.join("d"))
        .env("XDG_STATE_HOME", iso_root.join("s"))
        .env("XDG_RUNTIME_DIR", iso_root.join("r"))
        .env_remove("ROAM_WEB_DIST_DIR")
        .env_remove("ULTRON_ROAM_GUEST_HOST");
    cmd
}

fn run_checked(cmd: &mut Command, label: &str) -> Output {
    let out = cmd.output().unwrap_or_else(|e| panic!("{label}: spawn failed: {e}"));
    assert!(
        out.status.success(),
        "{label} failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

fn package_bundle(out_dir: &Path, version: &str) -> (PathBuf, String) {
    let root = repo_root();
    let script = root.join("scripts/roam-release/package.sh");
    let mut cmd = Command::new("bash");
    cmd.arg(&script)
        .arg("--fast-debug")
        .arg("--out")
        .arg(out_dir)
        .arg("--version")
        .arg(version)
        .env("SOURCE_DATE_EPOCH", "1700000000")
        .env("CARGO_BUILD_JOBS", "4");
    let out = run_checked(&mut cmd, "package.sh --fast-debug");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.trim().is_empty()).collect();
    assert!(lines.len() >= 2, "expected archive path and sha256 line, got: {stdout}");
    let archive_path = PathBuf::from(lines[lines.len() - 2].trim());
    let sha_line = lines[lines.len() - 1].trim().to_owned();
    assert!(archive_path.is_file(), "missing archive {}", archive_path.display());
    (archive_path, sha_line)
}

fn extract_tarball(archive: &Path, dest: &Path) -> PathBuf {
    std::fs::create_dir_all(dest).expect("mkdir extract dest");
    let mut cmd = Command::new("tar");
    cmd.arg("-xzf").arg(archive).arg("-C").arg(dest);
    run_checked(&mut cmd, "tar -xzf");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(dest)
        .expect("read extract dest")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    assert_eq!(dirs.len(), 1, "expected 1 top-level bundle dir in {}", dest.display());
    dirs.remove(0)
}

#[test]
fn parity_ledger_and_58_pr_dag_coverage_complete() {
    let root = repo_root();
    let parity_path = root.join("scripts/roam-parity/ledger.json");
    let release_path = root.join("scripts/roam-release/parity-ledger.json");

    let parity = ParityLedger::from_file(&parity_path).expect("load roam-parity/ledger.json");
    parity.validate().expect("validate roam-parity/ledger.json");
    assert_eq!(parity.plugins.len(), 44);
    assert_eq!(parity.cli_commands.len(), 25);
    assert_eq!(parity.cli_flags.len(), 22);
    assert!(
        parity.plugins.iter().all(|p| p.parity_status == "verified"),
        "all 44 plugins must be verified in scripts/roam-parity/ledger.json"
    );
    assert!(
        parity.cli_commands.iter().all(|c| c.parity_status == "verified"),
        "all 25 CLI commands must be verified in scripts/roam-parity/ledger.json"
    );

    let builtin_dirs: BTreeSet<String> = std::fs::read_dir(root.join("crates/roam-plugins/src/builtin"))
        .expect("read builtin plugins dir")
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let ledger_slugs: BTreeSet<String> = parity.plugins.iter().map(|p| p.slug.clone()).collect();
    assert_eq!(
        builtin_dirs, ledger_slugs,
        "44 built-in Rust plugin dirs must match ledger slugs"
    );

    let rel = read_json(&release_path);
    assert_eq!(rel["summary"]["plugins_verified"], 44);
    assert_eq!(rel["summary"]["cli_commands_verified"], 25);
    assert_eq!(rel["summary"]["cli_flags_verified"], 22);
    assert_eq!(rel["summary"]["specs_verified"], 58);
    assert_eq!(rel["summary"]["open_phase1_blockers"], 0);

    let mut disk_specs: Vec<String> = std::fs::read_dir(root.join("specs"))
        .expect("read specs/")
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n == "roam" || n.starts_with("roam_"))
        .collect();
    disk_specs.sort();
    assert_eq!(disk_specs.len(), 58, "expected 58 specs/roam* directories");
    for spec in &disk_specs {
        let dir = root.join("specs").join(spec);
        assert!(dir.join("expected").is_file(), "missing expected in specs/{spec}");
        let has_tla = std::fs::read_dir(&dir)
            .expect("read spec dir")
            .filter_map(Result::ok)
            .any(|e| e.path().extension().is_some_and(|ext| ext == "tla"));
        assert!(has_tla, "missing .tla file in specs/{spec}");
    }

    let ledger_specs: Vec<String> = rel["specs"]
        .as_array()
        .expect("specs array")
        .iter()
        .map(|v| v.as_str().expect("spec string").to_owned())
        .collect();
    assert_eq!(ledger_specs, disk_specs, "release ledger specs must match disk");

    let mut disk_schemas: Vec<String> = std::fs::read_dir(root.join("packages/roam-sdk/schema"))
        .expect("read packages/roam-sdk/schema")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    disk_schemas.sort();
    assert!(!disk_schemas.is_empty());
    let ledger_schemas: Vec<String> = rel["schemas"]
        .as_array()
        .expect("schemas array")
        .iter()
        .map(|v| v.as_str().expect("schema string").to_owned())
        .collect();
    assert_eq!(ledger_schemas, disk_schemas);

    let followups = rel["followup_milestones"].as_array().expect("followup_milestones");
    assert!(
        followups
            .iter()
            .any(|m| m["id"] == "ERNDL-1059" && m["platform"] == "windows"),
        "Windows ERNDL-1059 must be tracked in followup_milestones"
    );
}

#[test]
fn reproducible_packaging_and_clean_room_install_outside_checkout() {
    let tmp = tempfile::tempdir_in(jsrt::fs::temp_dir()).expect("tempdir");
    let out_a = tmp.path().join("out-a");
    let out_b = tmp.path().join("out-b");
    let (tar_a, sha_a) = package_bundle(&out_a, "1.0.2");
    let (_tar_b, sha_b) = package_bundle(&out_b, "1.0.2");
    assert_eq!(
        sha_a, sha_b,
        "reproducible tarball SHA-256 mismatch across repeated builds"
    );

    let unpacked = extract_tarball(&tar_a, &tmp.path().join("unpacked"));
    run_checked(
        Command::new(unpacked.join("verify-bundle.sh"))
            .arg("--bundle")
            .arg(&unpacked),
        "verify-bundle.sh --bundle",
    );

    let prefix = tmp.path().join("p");
    let iso = tmp.path().join("i");
    for sub in ["h", "v", "a", "c", "d", "s", "r", "w"] {
        std::fs::create_dir_all(iso.join(sub)).expect("mkdir iso sub");
    }

    run_checked(
        Command::new(unpacked.join("install.sh")).arg("--prefix").arg(&prefix),
        "install.sh --prefix",
    );
    run_checked(
        Command::new(prefix.join("share/ultron-roam/verify-bundle.sh"))
            .arg("--prefix")
            .arg(&prefix),
        "verify-bundle.sh --prefix",
    );

    for lic in ["LICENSE", "NOTICE", "THIRD_PARTY_LICENSES.txt"] {
        let p = prefix.join("share/ultron-roam/licenses").join(lic);
        assert!(
            p.is_file() && std::fs::metadata(&p).expect("meta").len() > 0,
            "missing {lic}"
        );
    }

    let empty_cwd = iso.join("w");
    let ultron_bin = prefix.join("bin/ultron");
    let roam_bin = prefix.join("bin/ultron-roam");

    let ver_out = run_checked(
        isolated_command(&ultron_bin, &empty_cwd, &iso).arg("--version"),
        "clean-room ultron --version",
    );
    assert!(
        !String::from_utf8_lossy(&ver_out.stdout).trim().is_empty(),
        "ordinary ultron --version must succeed"
    );

    let paths_ultron = run_checked(
        isolated_command(&ultron_bin, &empty_cwd, &iso).args(["roam", "paths", "--json"]),
        "ultron roam paths --json",
    );
    let paths_roam = run_checked(
        isolated_command(&roam_bin, &empty_cwd, &iso).args(["paths", "--json"]),
        "ultron-roam paths --json",
    );
    let v_ultron: Value = serde_json::from_slice(&paths_ultron.stdout).expect("parse ultron roam paths");
    let v_roam: Value = serde_json::from_slice(&paths_roam.stdout).expect("parse ultron-roam paths");
    assert_eq!(v_ultron, v_roam, "ultron roam paths and ultron-roam paths must agree");

    let status_roam = isolated_command(&roam_bin, &empty_cwd, &iso)
        .arg("status")
        .output()
        .expect("ultron-roam status");
    let status_ultron = isolated_command(&ultron_bin, &empty_cwd, &iso)
        .args(["roam", "status"])
        .output()
        .expect("ultron roam status");
    assert_eq!(status_roam.status.code(), Some(1), "stopped status should exit 1");
    assert_eq!(status_roam.status.code(), status_ultron.status.code());
    assert_eq!(status_roam.stdout, status_ultron.stdout);
    assert!(String::from_utf8_lossy(&status_roam.stdout).contains("stopped"));

    for subcmd in [
        &["config", "check", "--json"][..],
        &["list", "--json"][..],
        &["plugin", "list", "--json"][..],
    ] {
        run_checked(
            isolated_command(&roam_bin, &empty_cwd, &iso).args(subcmd),
            &format!("ultron-roam {}", subcmd.join(" ")),
        );
        run_checked(
            isolated_command(&ultron_bin, &empty_cwd, &iso).arg("roam").args(subcmd),
            &format!("ultron roam {}", subcmd.join(" ")),
        );
    }

    // Tamper detection: mutating a bundled doc must cause offline verifier to fail
    let doc_path = prefix.join("share/ultron-roam/docs/README.md");
    let orig = std::fs::read(&doc_path).expect("read doc");
    std::fs::write(&doc_path, b"tampered").expect("tamper doc");
    let bad = Command::new(prefix.join("share/ultron-roam/verify-bundle.sh"))
        .arg("--prefix")
        .arg(&prefix)
        .output()
        .expect("run verify on tampered prefix");
    assert!(!bad.status.success(), "tampered prefix must fail verify-bundle.sh");
    std::fs::write(&doc_path, orig).expect("restore doc");
    run_checked(
        Command::new(prefix.join("share/ultron-roam/verify-bundle.sh"))
            .arg("--prefix")
            .arg(&prefix),
        "verify-bundle.sh after restore",
    );
}

#[test]
fn upgrade_version_skew_and_rollback_restores_exact_v1_state() {
    let tmp = tempfile::tempdir_in(jsrt::fs::temp_dir()).expect("tempdir");
    let (tar_v1, _) = package_bundle(&tmp.path().join("pkg-v1"), "1.0.2-v1");
    let (tar_v2, _) = package_bundle(&tmp.path().join("pkg-v2"), "1.0.2-v2");
    let bundle_v1 = extract_tarball(&tar_v1, &tmp.path().join("extract-v1"));
    let bundle_v2 = extract_tarball(&tar_v2, &tmp.path().join("extract-v2"));
    let prefix = tmp.path().join("upgrade-prefix");

    run_checked(
        Command::new(bundle_v1.join("install.sh")).arg("--prefix").arg(&prefix),
        "install v1",
    );
    let manifest_path = prefix.join("share/ultron-roam/release-manifest.json");
    let v1_manifest_raw = std::fs::read_to_string(&manifest_path).expect("read v1 manifest");
    let v1_manifest: Value = serde_json::from_str(&v1_manifest_raw).expect("parse v1 manifest");
    assert_eq!(v1_manifest["version"], "1.0.2-v1");

    run_checked(
        Command::new(bundle_v2.join("install.sh")).arg("--prefix").arg(&prefix),
        "upgrade to v2",
    );
    let v2_manifest = read_json(&manifest_path);
    assert_eq!(v2_manifest["version"], "1.0.2-v2");
    assert_ne!(
        v1_manifest["version"], v2_manifest["version"],
        "old-tab generation skew must be detectable across v1 -> v2 upgrade"
    );
    let latest_snap =
        std::fs::read_to_string(prefix.join("share/ultron-roam/snapshots/latest")).expect("read snapshots/latest");
    assert!(
        latest_snap.trim().starts_with("1.0.2-v1-"),
        "expected v1 pre-upgrade snapshot, got {latest_snap}"
    );

    run_checked(
        Command::new(prefix.join("share/ultron-roam/rollback.sh"))
            .arg("--prefix")
            .arg(&prefix),
        "rollback to v1",
    );
    let restored_raw = std::fs::read_to_string(&manifest_path).expect("read restored manifest");
    assert_eq!(
        restored_raw, v1_manifest_raw,
        "rollback must restore exact v1 release-manifest.json and artifact digests"
    );
}
