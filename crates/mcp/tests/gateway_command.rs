//! `/mcp`, ported from packages/coding-agent/test/ultron-native-mcp.test.ts ("/mcp reports status,
//! connects, disconnects and disables; session start waits for no server", "a profile without MCP
//! servers registers no gateway tool") with its literal expectations.

use crate::common::{json_map, python, tempdir};
use mcp::config::{Scope, ServerEntry};
use mcp::gateway::{Gateway, GatewayOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ultron_json::{JsonMap, JsonValue};

fn server_entry(name: &str, log: &Path, extra: JsonMap) -> ServerEntry {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fake_gateway_server.py");
    let mut config = json_map([
        ("command", JsonValue::from(python())),
        (
            "args",
            JsonValue::Array(vec![
                JsonValue::from(script.display().to_string()),
                JsonValue::from("beta"),
                JsonValue::from(log.display().to_string()),
            ]),
        ),
    ]);
    for (key, value) in extra {
        config.insert(key, value);
    }
    ServerEntry {
        name: name.into(),
        config,
        source: "test".into(),
        scope: Scope::Global,
    }
}

fn started(log: &PathBuf) -> bool {
    std::fs::read_to_string(log).is_ok_and(|text| text.contains("initialize"))
}

fn build_gateway(servers: Vec<ServerEntry>, dir: &Path) -> Arc<Gateway> {
    Gateway::new(GatewayOptions {
        agent_dir: dir.to_path_buf(),
        project_trusted: true,
        servers: Some(servers),
        env: mcp::connection::ConnectionEnv {
            cwd: dir.to_path_buf(),
            home: dir.to_path_buf(),
            ..Default::default()
        },
        open_url: None,
    })
}

fn call(gateway: &Gateway, params: JsonMap) -> JsonValue {
    gateway.execute(&params, None).unwrap()
}

#[test]
fn command_status_connect_disable() {
    let dir = tempdir();
    let (lazy_log, eager_log) = (dir.path().join("lazy.log"), dir.path().join("eager.log"));
    let gateway = build_gateway(
        vec![
            server_entry("lazy", &lazy_log, JsonMap::new()),
            server_entry(
                "eager",
                &eager_log,
                json_map([("lifecycle", JsonValue::from("eager"))]),
            ),
        ],
        dir.path(),
    );

    gateway.start(None);
    gateway.settle();
    assert!(started(&eager_log));
    assert!(!started(&lazy_log));
    assert!(gateway.command("").0.contains("lazy: not connected"));
    assert_eq!(
        gateway.command("connect lazy").0,
        "Connected to lazy (2 tools)."
    );
    assert!(
        gateway
            .command("tools lazy")
            .0
            .contains("lazy_echo: Beta echo")
    );
    assert_eq!(
        gateway.command("disconnect lazy").0,
        "Disconnected \"lazy\". The next call connects it again."
    );
    assert_eq!(
        gateway.command("disable lazy").0,
        "Disabled \"lazy\" for this session."
    );
    assert_eq!(
        call(&gateway, json_map([("server", JsonValue::from("lazy"))]))
            .get("details")
            .and_then(|details| details.get("error"))
            .and_then(JsonValue::as_str),
        Some("server_disabled")
    );
    assert_eq!(
        gateway.command("enable lazy").0,
        "Enabled \"lazy\" for this session."
    );
    assert_eq!(
        call(&gateway, json_map([("server", JsonValue::from("lazy"))]))
            .get("details")
            .and_then(|details| details.get("count"))
            .and_then(JsonValue::as_u64),
        Some(2)
    );
    assert_eq!(
        gateway.command("login lazy").0,
        "MCP server \"lazy\" does not use OAuth sign-in."
    );

    let usage = gateway.command("frobnicate");
    assert!(usage.0.contains("Usage: /mcp"), "{usage:?}");
    assert_eq!(usage.1, "warning");
    assert_eq!(
        gateway.command("connect nope"),
        (
            "MCP: No MCP server \"nope\". Servers: lazy, eager".to_string(),
            "error".to_string()
        )
    );
    gateway.close();
}

#[test]
fn command_edits_defining_file() {
    let dir = tempdir();
    let log = dir.path().join("x.log");
    let file = dir.path().join("mcp.json");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/fake_gateway_server.py");
    let template = concat!(
        "{\n    \"mcpServers\": {\n        \"x\": {\n",
        "            \"command\": \"@PY@\",\n",
        "            \"args\": [\"@SCRIPT@\", \"beta\", \"@LOG@\"]\n",
        "        }\n    }\n}\n",
    );
    std::fs::write(
        &file,
        template
            .replace("@PY@", &python())
            .replace("@SCRIPT@", &script.display().to_string())
            .replace("@LOG@", &log.display().to_string()),
    )
    .unwrap();

    let gateway = Gateway::new(GatewayOptions {
        agent_dir: dir.path().to_path_buf(),
        env: mcp::connection::ConnectionEnv {
            cwd: dir.path().to_path_buf(),
            ..Default::default()
        },
        ..Default::default()
    });
    assert_eq!(gateway.command("connect x").0, "Connected to x (2 tools).");
    assert_eq!(
        gateway.command("disable x").0,
        format!("Disabled \"x\" in {}.", file.display())
    );

    let start = std::time::Instant::now();
    while !std::fs::read_to_string(&log).is_ok_and(|text| text.contains("eof")) {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(120),
            "the server was not closed"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert!(gateway.command("status").0.contains("x: disabled"));
    let saved = ultron_json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        saved
            .get("mcpServers")
            .and_then(|servers| servers.get("x"))
            .and_then(|srv| srv.get("enabled")),
        Some(&JsonValue::Bool(false))
    );
    assert!(
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("\n        \"x\": {")
    );
    assert_eq!(
        gateway.command("enable x").0,
        format!("Enabled \"x\" in {}.", file.display())
    );
    let saved = ultron_json::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        saved
            .get("mcpServers")
            .and_then(|servers| servers.get("x"))
            .and_then(|srv| srv.get("enabled")),
        None
    );
    gateway.close();
}

#[test]
fn empty_profile_has_no_gateway_tool() {
    let dir = tempdir();
    assert_eq!(build_gateway(Vec::new(), dir.path()).tool(), None);
}

#[test]
fn open_browser_platform_launcher() {
    use config::browser::browser_command;
    let url = "https://example.com/a?b=1&c=2";
    let strings = |items: &[&str]| {
        items
            .iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        browser_command("darwin", url),
        ("open".to_string(), strings(&[url]))
    );
    assert_eq!(
        browser_command("win32", url),
        (
            "rundll32".to_string(),
            strings(&["url.dll,FileProtocolHandler", url])
        )
    );
    assert_eq!(
        browser_command("linux", url),
        ("xdg-open".to_string(), strings(&[url]))
    );
    assert_eq!(
        browser_command("freebsd", url),
        ("xdg-open".to_string(), strings(&[url]))
    );
}

#[test]
fn browser_opener_uses_given_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let out = dir.path().join("opened");
    let launcher = bin.join("xdg-open");
    std::fs::write(
        &launcher,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$1\" \"$PATH\" \"$HOME\" > {}.tmp && mv {}.tmp {}\n",
            out.display(),
            out.display(),
            out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path = format!("{}:/usr/bin:/bin", bin.display());
    let open = config::browser::browser_opener(Some(path.clone()), Some("/h".into()), Vec::new());
    let url = "https://example.com/signin?b=1&c=$(touch pwned)";
    open(url);

    let start = std::time::Instant::now();
    while !out.exists() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(120),
            "the launcher never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        format!("{url}|{path}|/h\n")
    );
    assert!(!dir.path().join("pwned").exists());

    std::fs::remove_file(&out).unwrap();
    let empty = dir.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    config::browser::browser_opener(Some(empty.display().to_string()), None, Vec::new())(
        "https://example.com/x",
    );
    config::browser::browser_opener(None, None, Vec::new())("https://example.com/y");
    assert!(!out.exists());
}

#[test]
fn browser_opener_passes_desktop_vars() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let out = dir.path().join("env.txt");
    let launcher = bin.join("xdg-open");
    let script_body = format!(
        concat!(
            "#!/bin/sh\n",
            "printf '%s|%s|%s\\n' \"$DISPLAY\" \"$WAYLAND_DISPLAY\" \"$SECRET_TOKEN\" ",
            "> {out}.tmp && mv {out}.tmp {out}\n",
        ),
        out = out.display(),
    );
    std::fs::write(&launcher, script_body).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

    let path = format!("{}:/usr/bin:/bin", bin.display());
    let session = |name: &str| match name {
        "DISPLAY" => Some(":fake".to_string()),
        "WAYLAND_DISPLAY" => Some("wayland-fake".to_string()),
        "SECRET_TOKEN" => Some("nope".to_string()),
        _ => None,
    };
    let desktop = config::browser::opener_vars(&session);
    assert_eq!(
        desktop,
        vec![
            ("DISPLAY".to_string(), ":fake".to_string()),
            ("WAYLAND_DISPLAY".to_string(), "wayland-fake".to_string())
        ]
    );
    config::browser::browser_opener(Some(path), None, desktop)("https://example.com/d");

    let start = std::time::Instant::now();
    while !out.exists() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(120),
            "the launcher never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert_eq!(
        std::fs::read_to_string(&out).unwrap(),
        ":fake|wayland-fake|\n"
    );
}
