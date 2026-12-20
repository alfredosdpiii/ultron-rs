//! `ultron autoreview review <owner/repo#N>`, `status`, `once` with `autoreview.enabled: false`, and the
//! acknowledgement's logo, through `autoreview_cli::run_command_with` against the in-memory fake GitHub of
//! crates/review/tests/github_common (FakeHub behind the injected runner, a scripted engine): ported from
//! ultron-autoreview.test.ts with its literal expectations. No network, no real gh, no model.

use crate::json_ext::JsonExt;
use crate::github_common;

use cli::autoreview_cli::{Overrides, logo_text, run_command_with};
use github_common::{BOT, FakeEngine, FakeHub, FakePull, engine_result, head, major};
use ultron_json::JsonValue as Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn env_for(dir: &Path) -> cli::Env {
    let agent = dir.join("agent");
    let cache = dir.join("cache");
    let home = dir.to_path_buf();
    cli::Env {
        cwd: dir.to_path_buf(),
        home: home.clone(),
        var: Arc::new(move |key| match key {
            config::paths::ENV_AGENT_DIR => Some(agent.display().to_string()),
            review::settings::CACHE_DIR_ENV => Some(cache.display().to_string()),
            hindsight::resolve::HINDSIGHT_URL_ENV => Some("off".into()),
            "ULTRON_LSP" => Some("off".into()),
            "ULTRON_MEMORANTADO_URL" => Some("off".into()),
            "HOME" => Some(home.display().to_string()),
            _ => None,
        }),
        package: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../repo/packages/coding-agent"),
    }
}

fn run(env: &cli::Env, overrides: &Overrides, args: &[&str]) -> (i32, String, String) {
    let args: Vec<String> = args.iter().map(std::string::ToString::to_string).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run_command_with(&args, env, overrides, &mut out, &mut err);
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

/// "review <owner/repo#N> --dry-run --json reviews one pull request as the host's active account".
#[test]
fn cli_autoreview_review_pull_request_dry_run_then_status() {
    let dir = crate::test_temp::tempdir().unwrap();
    let env = env_for(dir.path());
    let hub = FakeHub::new();
    hub.add_account(BOT, "github.com", true);
    hub.add_account("second", "github.com", false);
    hub.add_pull(FakePull::new("o", "r", 1));
    let engine = FakeEngine::new(vec![Ok(engine_result(json!({"findings": [major()]})))]);
    let overrides = Overrides {
        runner: Some(hub.clone()),
        engine: Some(engine.clone()),
    };
    let (code, out, err) = run(&env, &overrides, &["review", "o/r#1", "--dry-run", "--json"]);
    assert_eq!(code, 0, "{err}");
    let printed: Value = ultron_json::from_json_str(&out).unwrap();
    assert_eq!(printed.at("kind"), "dry-run");
    assert_eq!(printed.at("verdict"), "request_changes");
    assert_eq!(printed.at("event"), "REQUEST_CHANGES");
    assert_eq!(printed.at("sha"), head());
    assert_eq!(printed.at("inlineComments"), 1);
    assert_eq!(printed.at("findings").idx(0).at("posted"), "inline");
    let files = printed.at("files").as_array().unwrap();
    assert!(Path::new(files[0].as_str().unwrap()).exists());
    assert!(hub.api("^POST ").is_empty());
    assert_eq!(engine.specs().len(), 1);
    // status shows the account and the recorded review.
    let (code, out, _) = run(&env, &overrides, &["status"]);
    assert_eq!(code, 0);
    assert!(out.contains("ultron-bot (github.com): last poll never"), "{out}");
    let line = ultron_regex::Regex::new(
        r"github\.com/o/r#1 aaaaaaa as ultron-bot: dry-run request_changes, 1 findings, pipeline 42 s",
    )
    .unwrap();
    assert!(line.is_match(&out), "{out}");
    assert!(
        out.starts_with("Posting: on; poll every 45 s; up to 3 reviews at once; model the default model\n"),
        "{out}"
    );
    let (code, out, _) = run(&env, &overrides, &["status", "--json"]);
    assert_eq!(code, 0);
    let status: Value = ultron_json::from_json_str(&out).unwrap();
    assert_eq!(status.at("accounts").idx(0).at("login"), BOT);
    assert_eq!(status.at("recent").idx(0).at("outcome"), "dry-run");
    assert_eq!(status.at("queue"), json!([]));
    assert_eq!(status.at("daemon"), Value::Null);
    // An unknown pull request target is a usage error.
    let (code, _, err) = run(&env, &overrides, &["review", "nonsense"]);
    assert_eq!(code, 2);
    assert!(err.contains("not a pull request: nonsense"), "{err}");
    // A host gh is not logged in to.
    let (code, _, err) = run(&env, &overrides, &["review", "https://ghe.example.com/o/r/pull/1"]);
    assert_eq!(code, 1);
    assert!(err.contains("gh is not logged in to ghe.example.com"), "{err}");
}

/// "with autoreview.enabled false (/autoreview off), once and run poll nothing and say why".
#[test]
fn cli_autoreview_disabled_polls_nothing() {
    let dir = crate::test_temp::tempdir().unwrap();
    let env = env_for(dir.path());
    std::fs::create_dir_all(dir.path().join("agent")).unwrap();
    std::fs::write(
        dir.path().join("agent/settings.json"),
        json!({"autoreview": {"enabled": false}}).to_string(),
    )
    .unwrap();
    let hub = FakeHub::new();
    hub.add_account(BOT, "github.com", true);
    let engine = FakeEngine::new(Vec::new());
    let overrides = Overrides {
        runner: Some(hub.clone()),
        engine: Some(engine.clone()),
    };
    for command in ["once", "run"] {
        let (code, _, err) = run(&env, &overrides, &[command, "--json"]);
        assert_eq!(code, 0);
        assert!(err.contains("autoreview is off (autoreview.enabled: false"), "{err}");
    }
    assert!(engine.specs().is_empty());
    assert!(hub.api("^GET notifications").is_empty());
}

/// The acknowledgement's art: the TUI's half-size logo, trimmed (`logoText`, recorded in review's settings.json).
#[test]
fn cli_autoreview_logo_text_matches_typescript() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../review/fixtures/settings.json");
    let settings: Value = ultron_json::from_json_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(logo_text(), settings.at("logo").as_str().unwrap());
}

/// `once --json`: one poll cycle; a requested review is acknowledged and reviewed (here as a dry run), and every
/// outcome is listed with its pull request and account; the daemon lock is released afterwards.
#[test]
fn cli_autoreview_once_reviews_what_is_due() {
    let dir = crate::test_temp::tempdir().unwrap();
    let env = env_for(dir.path());
    let hub = FakeHub::new();
    hub.add_account(BOT, "github.com", true);
    hub.add_pull(FakePull::new("o", "r", 1).requested(&[BOT]));
    hub.lock().notifications = vec![github_common::Notification::new("review_requested", 1)];
    let engine = FakeEngine::new(vec![Ok(engine_result(json!({"findings": [major()]})))]);
    let overrides = Overrides {
        runner: Some(hub.clone()),
        engine: Some(engine.clone()),
    };
    let (code, out, err) = run(&env, &overrides, &["once", "--json", "--dry-run"]);
    assert_eq!(code, 0, "{err}");
    let printed: Value = ultron_json::from_json_str(&out).unwrap();
    let reviews = printed.at("reviews").as_array().unwrap();
    assert_eq!(reviews.len(), 1, "{printed}");
    assert_eq!(reviews[0].at("pull"), "github.com/o/r#1");
    assert_eq!(reviews[0].at("account"), BOT);
    assert_eq!(reviews[0].at("kind"), "dry-run");
    assert_eq!(reviews[0].at("verdict"), "request_changes");
    assert_eq!(engine.specs().len(), 1);
    assert_eq!(hub.api("^GET notifications").len(), 1);
    // The lock is free again: a second cycle runs. A dry run posted nothing, so with posting on the same commit is
    // reviewed again and posted (as the TS "dry run ... later real post").
    let (code, out, _) = run(&env, &overrides, &["once", "--json"]);
    assert_eq!(code, 0);
    let printed: Value = ultron_json::from_json_str(&out).unwrap();
    let kinds: Vec<&str> = printed.at("reviews")
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.at("kind").as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["posted"]);
    assert_eq!(engine.specs().len(), 2);
    assert_eq!(hub.api("^POST repos/o/r/pulls/1/reviews").len(), 1);
    // No account at all is an error.
    let empty = FakeHub::new();
    let overrides = Overrides {
        runner: Some(empty),
        engine: Some(engine),
    };
    let (code, _, err) = run(&env, &overrides, &["once"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("gh is not logged in to any account (gh auth login)"),
        "{err}"
    );
}

/// The status line of a recent review: outcome, verdict, findings, pipeline, tag to ack (one decimal), ack to
/// review, pickup to post, cost and the stages (`describeStages`), newest first.
#[test]
fn cli_autoreview_status_renders_recent_reviews() {
    let dir = crate::test_temp::tempdir().unwrap();
    let env = env_for(dir.path());
    std::fs::create_dir_all(dir.path().join("agent/autoreview")).unwrap();
    let state = json!({"version": 1, "accounts": {}, "pulls": {}, "queue": ["github.com/x a (reviewing)"], "recent": [
        {"account": "github.com/old-bot", "pull": "github.com/o/r#2", "sha": "b".repeat(40), "at": "2026-10-01T00:00:00.000Z",
         "outcome": "posted", "findings": 0, "totalMs": 1000, "pickupToPostMs": 2000},
        {"account": "github.com/ultron-bot", "pull": "github.com/o/r#1", "sha": "a".repeat(40), "at": "2026-10-02T00:00:00.000Z",
         "outcome": "posted", "verdict": "request_changes", "findings": 2, "totalMs": 42400, "tagToAckMs": 4000,
         "ackToPostMs": 50400, "pickupToPostMs": 54600, "costUsd": 0.314,
         "stages": {"scopeMs": 400, "findMs": 31000, "deepMs": 0, "verifyMs": 19500}}]});
    std::fs::write(dir.path().join("agent/autoreview/state.json"), state.to_string()).unwrap();
    let overrides = Overrides {
        runner: Some(FakeHub::new()),
        engine: None,
    };
    let (code, out, _) = run(&env, &overrides, &["status"]);
    assert_eq!(code, 0);
    let expected = "Recent reviews:\n  2026-10-02T00:00:00.000Z  github.com/o/r#1 aaaaaaa as ultron-bot: posted request_changes, 2 findings, pipeline 42 s, tag to ack 4.0 s, ack to review 50 s, pickup to post 55 s, $0.31; scope 0 s, find 31 s, verify 20 s\n  2026-10-01T00:00:00.000Z  github.com/o/r#2 bbbbbbb as old-bot: posted, 0 findings, pipeline 1 s, pickup to post 2 s\n";
    assert!(out.ends_with(expected), "{out}");
    assert!(
        out.contains("\nAccounts:\n  none (gh auth login)\n\nQueue: \n  github.com/x a (reviewing)\n"),
        "{out}"
    );
}

/// Every gh token the daemon reads is a known secret (`TokenStore` `registerSecretValues`, accounts.ts): a log line
/// carrying it (here a GitHub failure whose body echoes it) is written masked to the autoreview log.
#[test]
fn cli_autoreview_daemon_log_masks_the_gh_token() {
    let dir = crate::test_temp::tempdir().unwrap();
    let env = env_for(dir.path());
    let hub = FakeHub::new();
    let token = hub.add_account(BOT, "github.com", true);
    hub.add_pull(FakePull::new("o", "r", 1).requested(&[BOT]));
    hub.lock().notifications = vec![github_common::Notification::new("review_requested", 1)];
    hub.fail("GET repos/o/r/pulls/1", 500, &[], &format!("upstream echoed {token}"));
    let engine = FakeEngine::new(vec![]);
    let overrides = Overrides {
        runner: Some(hub),
        engine: Some(engine),
    };
    let (code, _, err) = run(&env, &overrides, &["once", "--json", "--dry-run"]);
    assert_eq!(code, 0, "{err}");
    let logs = dir.path().join("agent/autoreview/logs");
    let text: String = std::fs::read_dir(&logs)
        .unwrap_or_else(|e| panic!("{}: {e}", logs.display()))
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    assert!(
        text.contains("the decision failed: GitHub GET repos/o/r/pulls/1: 500 upstream echoed [REDACTED:known_secret]"),
        "{text}"
    );
    assert!(!text.contains(&token), "{text}");
}
