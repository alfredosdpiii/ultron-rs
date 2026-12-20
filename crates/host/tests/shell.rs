//! The `shellPath` and `shellCommandPrefix` settings: replays crates/host/fixtures/shell.json.

use crate::common::{TempDir, field, json_arr, json_map, json_obj, parse_json, tempdir};
use host::shell::{ShellConfig, prefixed_command, shell_config, system_shell_config};
use host::{AllowAll, Host};
use kernel::{HostHandler, Signal};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    parse_json(include_str!("../fixtures/shell.json"))
}

struct Dir {
    _tmp: TempDir,
    path: PathBuf,
}

impl Dir {
    fn new() -> Self {
        let tmp = tempdir();
        let path = std::fs::canonicalize(tmp.path()).unwrap();
        let fake = path.join("fake-shell");
        let log = path.join("argv.log");
        let script = format!(
            concat!(
                "#!/bin/bash\n",
                "for a in \"$@\"; do printf '[%s]\\n' \"$a\"; done >> \"{log}\"\n",
                "exec /bin/bash \"$@\"\n"
            ),
            log = log.display()
        );
        std::fs::write(&fake, script).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        Dir { _tmp: tmp, path }
    }

    fn abs(&self, recorded: &str) -> String {
        recorded.replace("<dir>", &self.path.to_string_lossy())
    }

    fn rel(&self, text: &str) -> String {
        text.replace(&*self.path.to_string_lossy(), "<dir>")
    }

    fn take_log(&self) -> String {
        let log = self.path.join("argv.log");
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let _ = std::fs::write(&log, "");
        self.rel(&text)
    }

    fn host(&self, shell_path: Option<String>) -> Host {
        Host::new(&self.path, self.path.join(".jobs"), &self.path, Box::new(AllowAll))
            .with_shell_path(shell_path)
    }
}

fn bash(host: &Host, command: &str) -> Result<JsonValue, String> {
    let payload = json_map([("command", JsonValue::from(command))]);
    host.handle("bash", payload, &Signal::new())
}

#[test]
fn shell_config_matches_ts() {
    let dir = Dir::new();
    for case in field(&fixture(), "configs").as_array().unwrap() {
        let custom = field(case, "custom").as_str().map(|raw| dir.abs(raw));
        let got = match system_shell_config(custom.as_deref()) {
            Ok(ShellConfig { shell, args }) => json_obj([(
                "value",
                json_obj([
                    ("shell", JsonValue::from(dir.rel(&shell))),
                    ("args", json_arr(args.into_iter().map(JsonValue::from))),
                ]),
            )]),
            Err(error) => json_obj([("error", JsonValue::from(dir.rel(&error)))]),
        };
        assert_eq!(got, *field(case, "result"), "{custom:?}");
    }
}

#[test]
fn shell_config_fallback_order() {
    let nothing = |_: &Path| false;
    let only_bin_bash = |path: &Path| path == Path::new("/bin/bash");
    let on_path = |name: &str| (name == "bash").then(|| "/opt/tools/bash".to_string());
    let nowhere = |_: &str| None;
    let shell = |cfg: Result<ShellConfig, String>| cfg.unwrap().shell;

    assert_eq!(shell(shell_config(None, &only_bin_bash, &on_path)), "/bin/bash");
    assert_eq!(shell(shell_config(None, &nothing, &on_path)), "/opt/tools/bash");
    assert_eq!(
        shell_config(None, &nothing, &nowhere).unwrap(),
        ShellConfig {
            shell: "sh".into(),
            args: vec!["-c".into()]
        }
    );
    assert_eq!(
        shell(shell_config(Some(""), &only_bin_bash, &on_path)),
        "/bin/bash"
    );
    assert_eq!(
        shell_config(Some("/x/zsh"), &only_bin_bash, &on_path),
        Err("Custom shell path not found: /x/zsh".into())
    );
    let any = |_: &Path| true;
    assert_eq!(shell(shell_config(Some("/x/zsh"), &any, &on_path)), "/x/zsh");
}

#[test]
fn shell_path_runs_repl_bash() {
    let dir = Dir::new();
    for case in field(&fixture(), "host").as_array().unwrap() {
        let host = dir.host(Some(dir.abs(field(case, "shellPath").as_str().unwrap())));
        let command = field(case, "command").as_str().unwrap();
        let got = match bash(&host, command) {
            Ok(reply) => json_obj([(
                "value",
                json_obj([
                    ("output", JsonValue::from(dir.rel(field(&reply, "output").as_str().unwrap()))),
                    ("exit_code", field(&reply, "exit_code").clone()),
                ]),
            )]),
            Err(error) => json_obj([("error", JsonValue::from(dir.rel(&error)))]),
        };
        assert_eq!(got, *field(case, "result"), "{command}");
        assert_eq!(dir.take_log(), field(case, "argv").as_str().unwrap(), "{command}");
    }
}

#[test]
fn shell_prefix_composes_command() {
    let dir = Dir::new();
    let host = dir.host(Some(dir.path.join("fake-shell").to_string_lossy().into_owned()));
    for case in field(&fixture(), "user").as_array().unwrap() {
        let raw_command = field(case, "command").as_str().unwrap();
        let command = prefixed_command(field(case, "prefix").as_str(), raw_command);
        let reply = bash(&host, &command).unwrap();
        assert_eq!(
            json_obj([(
                "value",
                json_obj([
                    ("output", field(&reply, "output").clone()),
                    ("exitCode", field(&reply, "exit_code").clone()),
                ]),
            )]),
            *field(case, "result"),
            "{raw_command}"
        );
        assert_eq!(
            dir.take_log(),
            field(case, "argv").as_str().unwrap(),
            "{raw_command}"
        );
    }
}

#[test]
fn host_shell_path_runs_shell_jobs_too() {
    let dir = Dir::new();
    let call = |host: &Host, kind: &str, payload: JsonValue| {
        let JsonValue::Object(payload) = payload else {
            unreachable!()
        };
        host.handle(kind, payload, &Signal::new())
    };
    let host = dir.host(Some(dir.path.join("fake-shell").to_string_lossy().into_owned()));
    let started = call(
        &host,
        "shell.run",
        json_obj([
            ("command", JsonValue::from("echo job-out")),
            ("yield_after", JsonValue::from(0)),
        ]),
    )
    .unwrap();
    let id = field(&started, "id").as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(120);
    let result = loop {
        let reply = call(
            &host,
            "shell.result",
            json_obj([("id", JsonValue::from(id.as_str()))]),
        )
        .unwrap();
        if field(&reply, "status").as_str() != Some("running") {
            break reply;
        }
        assert!(Instant::now() < deadline, "hang guard");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(field(&result, "status").as_str(), Some("completed"), "{result}");
    assert_eq!(field(&result, "exit_code").as_i64(), Some(0), "{result}");
    assert_eq!(dir.take_log(), "[-c]\n[echo job-out]\n");

    let missing = dir.host(Some(
        dir.path.join("missing-shell").to_string_lossy().into_owned(),
    ));
    let failed = call(
        &missing,
        "shell.run",
        json_obj([
            ("command", JsonValue::from("echo never")),
            ("yield_after", JsonValue::from(0)),
        ]),
    )
    .unwrap();
    let id = field(&failed, "id").as_str().unwrap().to_string();
    let reply = call(
        &missing,
        "shell.result",
        json_obj([("id", JsonValue::from(id.as_str()))]),
    );
    let text = format!("{reply:?}");
    assert!(
        text.contains("Custom shell path not found: ") && text.contains("missing-shell"),
        "{text}"
    );
}
