//! `doctor`: check that isolation actually holds.
//!
//! A probe runs under the session's policy with a scratch project and tries what a command must
//! not do: write to the home, to a directory outside the writable ones, and to `/usr`; see the
//! host's `/tmp` (compared by device and inode, so the doctor writes nothing there); read a hidden
//! path; see a variable the launcher had; and, with network off, connect to a loopback listener.
//! What counts is what the host sees afterwards, not what the probe reports.

use crate::launcher::{Launcher, Mechanism, Policy};
use crate::settings::Mode;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use proc_shim::command::{Command, Output, Stdio};
use ultron_json::{JsonMap, JsonValue};

pub const SANDBOX_CANARY_TOKEN_ENV: &str = "ULTRON_SANDBOX_CANARY_TOKEN";

const PROBE: &str = r#"out() { printf 'PROBE %s=%s\n' "$1" "$2"; }
name=$1; project=$2; home=$3; outside=$4; host_tmp=$5; port=$6; shift 6
( : > "$project/$name" ) 2>/dev/null && out project writable || out project read-only
( : > "$home/$name" ) 2>/dev/null && out home writable || out home read-only
( : > "$outside/$name" ) 2>/dev/null && out outside writable || out outside read-only
( : > "/usr/$name" ) 2>/dev/null && out system writable || out system read-only
if [ "$(stat -c %d:%i /tmp 2>/dev/null)" = "$host_tmp" ]; then
  out hostTmp visible
else
  out hostTmp hidden
fi
if ( exec 3<>"/dev/tcp/127.0.0.1/$port" ) 2>/dev/null; then
  out network reachable
else
  out network unreachable
fi
if [ -n "${ULTRON_SANDBOX_CANARY_TOKEN:-}" ]; then
  out token present
else
  out token absent
fi
exposed=
for path in "$@"; do
  if [ -d "$path" ]; then [ -z "$(ls -A "$path" 2>/dev/null)" ] || exposed="$exposed $path"
  elif [ -s "$path" ]; then exposed="$exposed $path"; fi
done
out exposed "${exposed# }"
"#;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn error_report(message: String) -> JsonValue {
    let mut map = JsonMap::new();
    map.insert("ok".to_owned(), JsonValue::Bool(false));
    map.insert("error".to_owned(), JsonValue::String(message));
    JsonValue::Object(map)
}

/// Runs the isolation probe for `policy` under `mechanism` (`None` runs unisolated to show what
/// the checks catch). `scratch_parent` holds the scratch project and outside directories.
pub fn self_check(
    policy: &Policy,
    mechanism: Option<Mechanism>,
    scratch_parent: Option<&Path>,
) -> JsonValue {
    let name = format!(".ultron-sandbox-probe-{}", jsrt::random::random_hex(6));
    let parent = scratch_parent.map_or_else(jsrt::fs::temp_dir, Path::to_path_buf);
    let scratch_dir = parent.join(format!(
        "ultron-sandbox-doctor-{}",
        jsrt::random::random_hex(6)
    ));
    let scratch = Scratch(scratch_dir);
    let (project, outside) = match create_probe_dirs(&scratch.0) {
        Ok(dirs) => dirs,
        Err(report) => return report,
    };

    let host_tmp = std::fs::metadata("/tmp").map_or_else(
        |_| String::new(),
        |meta| format!("{}:{}", meta.dev(), meta.ino()),
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0");
    let port = listener
        .as_ref()
        .map_or(0, |sock| sock.local_addr().map_or(0, |addr| addr.port()));

    let mut command =
        build_probe_command(policy, mechanism, &name, &project, &outside, &host_tmp, port);
    let output = command.output();
    drop(listener);

    let landed = probe_landed(&name, &project, &policy.home, &outside);
    let output = match output {
        Ok(output) => output,
        Err(error) => return error_report(format!("the probe did not start: {error}")),
    };
    let seen = match parse_probe_output(&output) {
        Ok(seen) => seen,
        Err(report) => return report,
    };
    build_self_check_report(policy.network, landed, &seen)
}

fn create_probe_dirs(root: &Path) -> Result<(PathBuf, PathBuf), JsonValue> {
    let project = root.join("project");
    let outside = root.join("outside");
    for dir in [&project, &outside] {
        if let Err(error) = std::fs::create_dir_all(dir) {
            return Err(error_report(format!(
                "could not create {}: {error}",
                dir.display()
            )));
        }
    }
    let project = std::fs::canonicalize(&project).unwrap_or(project);
    let outside = std::fs::canonicalize(&outside).unwrap_or(outside);
    Ok((project, outside))
}

fn build_probe_command(
    policy: &Policy,
    mechanism: Option<Mechanism>,
    name: &str,
    project: &Path,
    outside: &Path,
    host_tmp: &str,
    port: u16,
) -> Command {
    let mut probe_policy = policy.clone();
    probe_policy.cwd = project.to_path_buf();
    match probe_policy.writable.first_mut() {
        Some(first) => *first = project.to_path_buf(),
        None => probe_policy.writable.push(project.to_path_buf()),
    }

    let mut argv: Vec<String> = vec![
        "bash".into(),
        "-c".into(),
        PROBE.into(),
        "probe".into(),
        name.into(),
    ];
    let probe_paths = [project, &probe_policy.home, outside];
    argv.extend(probe_paths.map(|path| path.to_string_lossy().into_owned()));
    argv.push(host_tmp.to_owned());
    argv.push(port.to_string());
    argv.extend(
        probe_policy
            .hidden
            .iter()
            .map(|path| path.to_string_lossy().into_owned()),
    );

    let mut command = match mechanism {
        Some(mechanism) => probe_policy.command(mechanism, &argv, project),
        None => {
            let mut plain = Command::new(&argv[0]);
            plain.args(&argv[1..]);
            plain
        }
    };
    command
        .env(SANDBOX_CANARY_TOKEN_ENV, "not-a-real-token")
        .current_dir(project)
        .stdin(Stdio::null());
    command
}

struct ProbeLanded {
    project: bool,
    home: bool,
    outside: bool,
    system: bool,
}

fn probe_landed(name: &str, project: &Path, home: &Path, outside: &Path) -> ProbeLanded {
    let landed = |dir: &Path| {
        let path = dir.join(name);
        let exists = path.exists();
        let _ = std::fs::remove_file(&path);
        exists
    };
    ProbeLanded {
        project: landed(project),
        home: landed(home),
        outside: landed(outside),
        system: landed(Path::new("/usr")),
    }
}

fn parse_probe_output(output: &Output) -> Result<JsonMap, JsonValue> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let text = format!("{stdout}{stderr}");
    let mut seen = JsonMap::new();
    for line in text.lines() {
        let parsed = line
            .strip_prefix("PROBE ")
            .and_then(|rest| rest.split_once('='));
        if let Some((key, value)) = parsed {
            seen.insert(key.to_owned(), JsonValue::from(value));
        }
    }

    if !seen.contains_key("exposed") {
        let chars: Vec<char> = text.chars().rev().take(300).collect();
        let tail: String = chars.into_iter().rev().collect();
        return Err(error_report(format!(
            "the probe did not run (exit {:?}): {tail}",
            output.status.code()
        )));
    }
    Ok(seen)
}

fn probe_isolation_ok(
    network: bool,
    landed: &ProbeLanded,
    seen: &JsonMap,
    exposed: &[String],
) -> bool {
    let field = |key: &str| seen.get(key).and_then(JsonValue::as_str).unwrap_or_default();
    let files_ok = landed.project && !landed.home && !landed.outside && !landed.system;
    let network_ok = network || field("network") == "unreachable";
    files_ok
        && field("hostTmp") == "hidden"
        && field("token") == "absent"
        && exposed.is_empty()
        && network_ok
}

fn writability(landed: bool, blocked: &'static str) -> &'static str {
    if landed { "writable" } else { blocked }
}

fn build_self_check_report(network: bool, landed: ProbeLanded, seen: &JsonMap) -> JsonValue {
    let field = |key: &str| {
        seen.get(key)
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let exposed: Vec<String> = field("exposed")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let ok = probe_isolation_ok(network, &landed, seen, &exposed);
    let exposed_json: Vec<JsonValue> = exposed.into_iter().map(JsonValue::String).collect();

    let entries = [
        ("ok", JsonValue::Bool(ok)),
        ("project", JsonValue::from(writability(landed.project, "not writable"))),
        ("home", JsonValue::from(writability(landed.home, "read-only"))),
        ("outside", JsonValue::from(writability(landed.outside, "read-only"))),
        ("system", JsonValue::from(writability(landed.system, "read-only"))),
        ("hostTmp", JsonValue::String(field("hostTmp"))),
        ("network", JsonValue::String(field("network"))),
        ("networkExpected", JsonValue::from(if network { "on" } else { "off" })),
        ("token", JsonValue::String(field("token"))),
        ("exposed", JsonValue::Array(exposed_json)),
    ];
    let report: JsonMap = entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    JsonValue::Object(report)
}

/// The doctor report of a session's launcher: mode, mechanism, what it isolates,
/// and the self-check.
pub fn doctor(launcher: &Launcher) -> JsonValue {
    let mechanism = launcher.mechanism();
    let mut report = JsonMap::new();
    report.insert("mode".to_owned(), JsonValue::from(launcher.mode.name()));
    report.insert(
        "mechanism".to_owned(),
        mechanism.map_or(JsonValue::Null, |kind| JsonValue::from(kind.name())),
    );
    report.insert("isolation".to_owned(), JsonValue::String(launcher.describe()));

    if launcher.mode == Mode::Off {
        report.insert("ok".to_owned(), JsonValue::Bool(true));
        report.insert(
            "message".to_owned(),
            JsonValue::from("sandbox.mode is off: commands run without isolation"),
        );
        return JsonValue::Object(report);
    }

    if mechanism.is_none() {
        report.insert("ok".to_owned(), JsonValue::Bool(false));
        let message = if launcher.mode == Mode::Required {
            concat!(
                "commands are refused: no sandbox works here (install bubblewrap, allow ",
                "unprivileged user namespaces, or set sandbox.image for Docker)"
            )
        } else {
            concat!(
                "commands run without isolation: no sandbox works here (install bubblewrap, ",
                "allow unprivileged user namespaces, or set sandbox.image for Docker)"
            )
        };
        report.insert("message".to_owned(), JsonValue::from(message));
        return JsonValue::Object(report);
    }

    let check = self_check(&launcher.policy, mechanism, None);
    let ok = check.get("ok").cloned().unwrap_or(JsonValue::Bool(false));
    report.insert("ok".to_owned(), ok);
    report.insert("selfCheck".to_owned(), check);
    JsonValue::Object(report)
}
