//! Differential tests against crates/cli/fixtures/cli.json, recorded from the TypeScript CLI by
//! crates/cli/fixtures/generate.mjs.

use crate::json_ext::JsonExt;
use crate::recorded_version;
use cli::args::parse_args;
use cli::list_models::format_token_count;
use jsrt::collate::locale_compare;
use ultron_json::JsonValue as Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> Value {
    ultron_json::from_json_str(include_str!("../fixtures/cli.json")).expect("fixture parses")
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_string())
        .collect()
}

fn repo() -> PathBuf {
    config::paths::normalize(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

#[test]
fn cli_parse_args_matches_typescript() {
    let fx = fixture();
    let cases = fx.at("parse").as_array().unwrap();
    assert!(cases.len() > 100);
    for case in cases {
        let args = strings(case.at("args").as_value());
        assert_eq!(parse_args(&args).to_json(), case.at("result"), "parseArgs({args:?})");
    }
}

#[test]
fn cli_list_models_order_matches_typescript_locale_compare() {
    let fx = fixture();
    let expected: Vec<(String, String)> = fx.at("sorted")
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p.idx(0).as_str().unwrap().to_string(), p.idx(1).as_str().unwrap().to_string()))
        .collect();
    let mut actual = expected.clone();
    actual.reverse();
    actual.sort_by(|a, b| locale_compare(&a.0, &b.0).then_with(|| locale_compare(&a.1, &b.1)));
    assert_eq!(actual, expected);
}

#[test]
fn cli_list_models_locale_compare_sorts_whitespace_first() {
    // node 26.12.1: "a b".localeCompare("a_b") === -1, "a b".localeCompare("a1") === -1,
    // "My Project/x".localeCompare("My-Project/x") === -1 (ICU puts whitespace before punctuation and digits).
    use std::cmp::Ordering::Less;
    assert_eq!(locale_compare("a b", "a_b"), Less);
    assert_eq!(locale_compare("a b", "a1"), Less);
    assert_eq!(locale_compare("My Project/x", "My-Project/x"), Less);
}

#[test]
fn cli_format_token_count_rounds_like_to_fixed() {
    assert_eq!(format_token_count(999), "999");
    assert_eq!(format_token_count(1_000), "1K");
    assert_eq!(format_token_count(131_072), "131.1K");
    assert_eq!(format_token_count(131_250), "131.3K");
    assert_eq!(format_token_count(4_096), "4.1K");
    assert_eq!(format_token_count(1_000_000), "1M");
    assert_eq!(format_token_count(1_048_576), "1.0M");
    assert_eq!(format_token_count(1_050_000), "1.1M");
}

#[test]
fn cli_format_token_count_keeps_to_fixed_below_the_tie() {
    // node 26.12.1: (1150 / 1e3).toFixed(1) === "1.1", (2050 / 1e3).toFixed(1) === "2.0",
    // (1450000 / 1e6).toFixed(1) === "1.4": each quotient's double lies just below the decimal tie.
    assert_eq!(format_token_count(1_150), "1.1K");
    assert_eq!(format_token_count(2_050), "2.0K");
    assert_eq!(format_token_count(1_450_000), "1.4M");
}

/// The product version is an `x.y.z` no older than TypeScript's `VERSION` when the fixtures were recorded (cli.json's
/// `version`); the recordings' printed version is compared as this one.
#[test]
fn cli_version_is_the_recorded_typescript_version_or_newer() {
    let triple = |version: &str| -> Vec<u64> {
        let parts: Vec<u64> = version
            .split('.')
            .map(|p| p.parse().unwrap_or_else(|_| panic!("{version} is not x.y.z")))
            .collect();
        assert_eq!(parts.len(), 3, "{version} is not x.y.z");
        parts
    };
    assert!(
        triple(config::version()) >= triple(recorded_version::recorded()),
        "{} is older than the recorded {}",
        config::version(),
        recorded_version::recorded()
    );
}

/// The help's command lines after TypeScript's `autoreview` line: the subcommands only the Rust build dispatches
/// (or that TypeScript dispatched without listing them).
const RUST_COMMANDS: &str =
    "  ultron schedule <command>        Scheduled prompts of this instance's sessions (list, wake, cancel <id|name>)
  ultron session send <id> <msg|-> Send a message to a running session as the user's prompt
  ultron memory import <options>   Import Claude Code or Codex memory notes as Ultron memory records
  ultron memory migrate <options>  Copy Hindsight's memory into memorantado once (--to memorantado, --dry-run)
  ultron judge bench <cases.json>  Measure the judge seat's backends (Jev, d1) on labelled cases
  ultron optimize <pipeline>       Measure variants of judge, memory or autoreview on frozen test sets
  ultron skills <command>          Procedure skills waiting for your approval (proposals, show, approve, reject)
  ultron migrate <command>         Back up or restore the profile; import or export Pi sessions
  ultron mcp <command>             Configure MCP servers and sign in (add, remove, list, login, logout)
  ultron sandbox doctor            Check the shell sandbox a session in this directory gets
  ultron gc [--dry-run] [--days N] Reclaim orphaned snapshot temp files, old snapshots, and stale session logs
  ultron instances                 List the running server instances
  ultron durable [command]         The global durable instance: attach (default, takes ultron options), start, status, stop
  ultron service <command>         Run the durable instance as a user service (install, uninstall, status, restart, run)
  ultron trace check <file>        Report the prompt-cache resets of a request trace (ULTRON_REQUEST_TRACE)
  ultron acp [options]             Run as an Agent Client Protocol agent on stdio
  ultron claude [args...]          Run Claude Code as the root agent, with Ultron's REPL as its one tool
  ultron agy [args...]             Run Antigravity CLI (`agy`) in your terminal, with Ultron's REPL as its MCP server
  ultron watch [--once]            Show the RLM view of a running `ultron claude` session
  ultron guide [--for <who>]       Print the runtime guide (Ultron's, or the one `ultron claude` gives Claude Code)
  ultron-s [options] [prompt]      The durable instance's home session (--new, --session <id> [--home], --list)
";

/// Where the Rust help differs from TypeScript's (recorded line, Rust line; an empty Rust line removes it): the Pi
/// package commands (they only exit with "Pi packages are not supported"), the flags parsed but not applied
/// (`--prompt-template`, `--no-prompt-templates`, `--theme`, `--no-themes`: they warn), the TUI's default mode, the
/// tool flags, which are no read-only mode (the model's one tool, rlm, still writes files and runs commands), and the
/// autoreview ban commands (Rust only).
const RUST_HELP_EDITS: [(&str, &str); 13] = [
    (
        "  ultron autoreview <command>      Review pull requests automatically as your gh accounts (run, once, review, status)\n",
        "  ultron autoreview <command>      Review pull requests automatically as your gh accounts (run, once, review, status, ban, unban, bans)\n",
    ),
    (
        "  ultron install <source> [-l]     Install extension source and add to settings\n",
        "",
    ),
    (
        "  ultron remove <source> [-l]      Remove extension source from settings\n",
        "",
    ),
    ("  ultron uninstall <source> [-l]   Alias for remove\n", ""),
    (
        "  ultron list                      List installed extensions from settings\n",
        "",
    ),
    (
        "  ultron update [source|self|pi]   Update pi, extensions, or model catalogs\n",
        "  ultron update [self|--models]    Update Ultron itself or the model catalogs\n",
    ),
    (
        "  ultron <command> --help          Show help for install/remove/uninstall/update/list/config/auth/usage\n",
        "  ultron <command> --help          Show help for update/config/auth/usage/schedule/service\n",
    ),
    (
        "  --prompt-template <path>       Load a prompt template file or directory (can be used multiple times)\n",
        "",
    ),
    (
        "  --no-prompt-templates, -np     Disable prompt template discovery and loading\n",
        "",
    ),
    (
        "  --theme <path>                 Load a theme file or directory (can be used multiple times)\n",
        "",
    ),
    (
        "  --no-themes                    Disable theme discovery and loading\n",
        "",
    ),
    (
        "  --tui-mode <mode>              TUI mode: regular (default) or fullscreen\n",
        "  --tui-mode <mode>              TUI mode for this run: fullscreen (default) or regular\n",
    ),
    (
        "  # Read-only mode (no file modifications possible)\n",
        "  # Tool flags are no sandbox: the model's one tool is rlm, whose REPL can still write files and run commands\n",
    ),
];

/// A recorded TypeScript stdout with [`RUST_COMMANDS`] after its `ultron autoreview` help line and
/// [`RUST_HELP_EDITS`] applied (other output as is).
fn with_rust_commands(stdout: &str) -> String {
    let anchor = "  ultron autoreview <command>      Review pull requests automatically as your gh accounts (run, once, review, status)\n";
    if !stdout.contains(anchor) {
        return stdout.to_string();
    }
    let mut help = stdout.replacen(anchor, &format!("{anchor}{RUST_COMMANDS}"), 1);
    for (recorded, rust) in RUST_HELP_EDITS {
        assert!(help.contains(recorded), "the recorded help has no {recorded:?}");
        help = help.replacen(recorded, rust, 1);
    }
    help
}

/// `ultron --help` lists every subcommand the CLI dispatches before option parsing, in the help's column style
/// (except the internal ones: bare `ultron mcp`, Claude Code's `ultron hook`, and `server`/`client` behind
/// PI_EXPERIMENTAL=1); `schedule` was missing.
#[test]
fn cli_help_lists_every_dispatched_subcommand() {
    let tmp = crate::test_temp::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ultron"))
        .arg("--help")
        .current_dir(tmp.path())
        .env_clear()
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path())
        .env(config::paths::ENV_AGENT_DIR, tmp.path().join("agent"))
        .env(config::paths::ENV_SERVER_DIR, tmp.path().join("server"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let help = String::from_utf8(output.stdout).unwrap();
    let commands: Vec<&str> = help
        .split("\nCommands:\n")
        .nth(1)
        .unwrap()
        .split("\n\n")
        .next()
        .unwrap()
        .lines()
        .collect();
    for command in [
        "setup",
        "update",
        "config",
        "auth",
        "usage",
        "autoreview",
        "schedule",
        "memory import",
        "migrate",
        "mcp",
        "sandbox",
        "instances",
        "durable",
        "trace",
        "acp",
        "claude",
        "watch",
        "guide",
        "service",
        "skills",
    ] {
        let line = commands
            .iter()
            .find(|line| line.starts_with(&format!("  ultron {command} ")))
            .unwrap_or_else(|| panic!("`ultron {command}` is not listed:\n{help}"));
        // The description starts at the column every other command's does.
        assert!(
            line.len() > 35 && line[..35].ends_with("  ") && !line[35..].starts_with(' '),
            "{line:?}"
        );
    }
    // `ultron-s` (the durable home session) is listed in the same column.
    let home = commands
        .iter()
        .find(|l| l.starts_with("  ultron-s "))
        .expect("ultron-s is listed");
    assert!(home[..35].ends_with("  ") && !home[35..].starts_with(' '), "{home:?}");
    // The subcommands' own names of what they take: schedule's wake, durable's start/attach.
    let line = |name: &str| {
        commands
            .iter()
            .find(|l| l.starts_with(name))
            .copied()
            .unwrap_or_default()
    };
    assert!(line("  ultron schedule ").contains("wake"), "{help}");
    assert!(line("  ultron durable ").contains("attach") && line("  ultron durable ").contains("start"));
    // No Pi package commands: they only exit with "Pi packages are not supported".
    for gone in ["install", "remove", "uninstall", "list"] {
        assert!(
            !commands.iter().any(|l| l.starts_with(&format!("  ultron {gone} "))),
            "`ultron {gone}` is listed:\n{help}"
        );
    }
    // No option the run parses and drops; the TUI mode's default is the settings' (fullscreen); the tool flags
    // promise no read-only mode.
    for dropped in [
        "--prompt-template",
        "--no-prompt-templates",
        "--theme <path>",
        "--no-themes",
    ] {
        assert!(!help.contains(dropped), "{dropped} is listed:\n{help}");
    }
    assert!(
        help.contains("TUI mode for this run: fullscreen (default) or regular"),
        "{help}"
    );
    assert!(!help.contains("Read-only mode"), "{help}");
}

/// Runs the `ultron` binary for every recorded argument vector in the same private layout the generator used and
/// compares stdout, stderr and exit code.
#[test]
fn cli_binary_matches_typescript_cli() {
    let fx = fixture();
    let repo = repo().display().to_string();
    for case in fx.at("process").as_array().unwrap() {
        let tmp = crate::test_temp::tempdir().unwrap();
        let tmp_path = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(tmp_path.join("work")).unwrap();
        std::fs::create_dir(tmp_path.join("agent")).unwrap();
        if let Some(auth) = case.get("auth") {
            std::fs::write(tmp_path.join("agent/auth.json"), auth.to_string()).unwrap();
        }
        if let Some(files) = case.get("files").and_then(Value::as_object) {
            for (p, text) in files {
                match text.as_str() {
                    Some(text) => std::fs::write(tmp_path.join(p), text).unwrap(),
                    None => std::fs::create_dir(tmp_path.join(p)).unwrap(),
                }
            }
        }
        let args = strings(case.at("args").as_value());
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ultron"));
        cmd.args(&args)
            .current_dir(tmp_path.join("work"))
            .env_clear()
            .env("ULTRON_HINDSIGHT_URL", "off")
            .env("ULTRON_LSP", "off")
            .env("ULTRON_MEMORANTADO_URL", "off")
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &tmp_path)
            .env(config::paths::ENV_AGENT_DIR, tmp_path.join("agent"))
            .env(config::paths::ENV_SERVER_DIR, tmp_path.join("server"));
        if let Some(env) = case.get("env").and_then(Value::as_object) {
            for (k, v) in env {
                cmd.env(k, v.as_str().unwrap());
            }
        }
        let output = cmd.output().unwrap();
        let tmp_text = tmp_path.display().to_string();
        let sub = |b: &[u8]| {
            String::from_utf8_lossy(b)
                .replace(&tmp_text, "<TMP>")
                .replace(&repo, "<REPO>")
        };
        assert_eq!(
            sub(&output.stdout),
            with_rust_commands(&recorded_version::current(case.at("stdout").as_str().unwrap())),
            "stdout of {args:?}"
        );
        assert_eq!(
            sub(&output.stderr),
            case.at("stderr").as_str().unwrap(),
            "stderr of {args:?}"
        );
        assert_eq!(
            output.status.code().map(i64::from),
            case.at("status").as_i64(),
            "exit code of {args:?}"
        );
    }
}

#[test]
fn cli_bare_prompt_without_a_model_reports_the_setup_hint() {
    // `ultron "hello"` runs the prompt (native-command.ts); with no model set up it fails with `noModelHint`'s "none"
    // hint after the error.
    let tmp = crate::test_temp::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_ultron"))
        .arg("hello")
        .current_dir(tmp.path())
        .env_clear()
        .env("ULTRON_HINDSIGHT_URL", "off")
        .env("ULTRON_LSP", "off")
        .env("ULTRON_MEMORANTADO_URL", "off")
        .env("HOME", tmp.path())
        .env(config::paths::ENV_AGENT_DIR, tmp.path().join("agent"))
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "Error: No model selected: pass --model <provider>/<id>\nNo model is configured. Run \"ultron setup\", or set a provider key such as ANTHROPIC_API_KEY or OPENAI_API_KEY.\n"
    );
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn cli_session_selector_resolves_native_sessions() {
    let tmp = crate::test_temp::tempdir().unwrap();
    let cwd = tmp.path().join("work");
    let dir = tmp.path().join("sessions");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir_all(dir.join("a")).unwrap();
    let header = |id: &str, cwd: &Path| {
        format!(
            r#"{{"v":4,"kind":"header","id":"{id}","storageVersion":1,"createdAt":1,"cwd":"{}"}}"#,
            cwd.display()
        ) + "\n{}\n"
    };
    std::fs::write(dir.join("a/one.jsonl"), header("abc123", &cwd)).unwrap();
    std::fs::write(dir.join("a/two.jsonl"), header("abd456", &cwd)).unwrap();
    std::fs::write(dir.join("a/other.jsonl"), header("abz789", Path::new("/elsewhere"))).unwrap();
    std::fs::write(dir.join("a/notes.txt"), header("abq000", &cwd)).unwrap();
    let sessions = session_journal::catalog::list(&dir, Some(&cwd.display().to_string()));
    let mut ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["abc123", "abd456"]);
    let select = |s: &str| cli::session::session_id_from_selector(s, &sessions, &cwd);
    assert_eq!(select("abc"), Ok("abc123".to_string()));
    assert_eq!(select("abd456"), Ok("abd456".to_string()));
    assert_eq!(select("ab"), Err("No native session found matching 'ab'".to_string()));
    assert_eq!(select("abz"), Err("No native session found matching 'abz'".to_string()));
    assert_eq!(select("../sessions/a/other.jsonl"), Ok("abz789".to_string()));
    assert!(session_journal::catalog::list(&tmp.path().join("missing"), None).is_empty());
}
