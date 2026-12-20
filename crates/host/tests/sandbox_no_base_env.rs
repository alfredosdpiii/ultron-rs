//! A sandboxed Host without a base environment never reads this process's environment.

use crate::common::{json_arr, json_obj, tempdir};
use host::{AllowAll, Host};
use sandbox::launcher::Mechanism;
use ultron_json::JsonValue;

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

#[test]
fn sandbox_ignores_process_env() {
    assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let settings = json_obj([(
        "sandbox",
        json_obj([
            ("mode", JsonValue::from("required")),
            (
                "env",
                json_arr([
                    JsonValue::from("CARGO_MANIFEST_DIR"),
                    JsonValue::from("HOME"),
                ]),
            ),
        ]),
    )]);
    let host = Host::new(&project, project.join(".jobs"), &project, Box::new(AllowAll))
        .sandboxed_with_mechanism(&settings, &root, None, Some(Mechanism::Bwrap));
    let policy = &host.launcher().unwrap().policy;
    assert_eq!(
        policy.launch,
        env(&[("PATH", "/usr/local/bin:/usr/bin:/bin")])
    );
    let home = root.display().to_string();
    assert_ne!(std::env::var("HOME").ok().as_deref(), Some(home.as_str()));
    let (tmp_name, tmp) = policy.env.last().unwrap();
    assert_eq!(tmp_name, "TMPDIR");
    assert!(
        tmp.starts_with(&format!("{home}/.ultron/agent/tmp/ultron-sandbox-")),
        "TMPDIR comes from the given home, never the process: {tmp}"
    );
    assert_eq!(
        policy.env[..2],
        env(&[("PATH", "/usr/local/bin:/usr/bin:/bin"), ("HOME", &home)])
    );
}
