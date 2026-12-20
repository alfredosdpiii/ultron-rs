//! A host given a base environment (`Host::with_base_env`) runs its commands from it, never from this process's.

use crate::common::{field, json_map, json_obj, tempdir};
use host::{AllowAll, Host};
use kernel::{HostHandler, Signal};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use ultron_json::JsonValue;

fn build_host(root: &Path) -> Host {
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tool = bin.join("w16tool");
    std::fs::write(
        &tool,
        "#!/bin/sh\necho \"fake $W16F_SESSION_ONLY $W16F_EXTRA\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    Host::new(root, root.join("jobs"), root, Box::new(AllowAll))
        .with_base_env(vec![
            ("PATH".into(), bin.display().to_string()),
            ("W16F_SESSION_ONLY".into(), "session".into()),
        ])
        .with_env(vec![("W16F_EXTRA".into(), "extra".into())])
}

#[test]
fn bash_and_jobs_use_base_env() {
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    let host = build_host(&root);
    let signal = Signal::new();
    let command = "w16tool; command -v ls || echo no-ls; echo \"[${CARGO_MANIFEST_DIR:-unset}]\"";

    let blocking = host
        .handle("bash", json_map([("command", JsonValue::from(command))]), &signal)
        .unwrap();
    assert_eq!(
        field(&blocking, "output").as_str(),
        Some("fake session extra\nno-ls\n[unset]\n")
    );

    let job = host
        .handle(
            "shell.run",
            json_map([
                ("command", JsonValue::from(command)),
                ("yield_after", JsonValue::from(0)),
            ]),
            &signal,
        )
        .unwrap();
    let done = host
        .handle(
            "shell.result",
            json_map([("id", field(&job, "id").clone())]),
            &signal,
        )
        .unwrap();
    assert_eq!(
        (
            field(&done, "status").as_str(),
            field(&done, "text").as_str()
        ),
        (
            Some("completed"),
            Some("fake session extra\nno-ls\n[unset]\n")
        )
    );
}

#[test]
fn sandbox_allowlist_uses_base_env() {
    let dir = tempdir();
    let root = dir.path().canonicalize().unwrap();
    let settings = json_obj([(
        "sandbox",
        json_obj([("mode", JsonValue::from("auto"))]),
    )]);
    let host = build_host(&root).sandboxed(&settings, &root, None);
    let env = &host.launcher().unwrap().policy.env;
    let path = env
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.as_str());
    assert_eq!(path, Some(root.join("bin").display().to_string().as_str()));
    assert!(!env.iter().any(|(key, _)| key == "HOME"), "{env:?}");
}
