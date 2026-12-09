#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use verify_store::VerifyStore;
use verify_store::codemods::parse_ast_grep_json;
use verify_store::contracts::is_openapi_spec;
use verify_store::deadcode::{parse_elixir_unused, ratchet_symbols};
use verify_store::detect::{Archetype, Language, detect_repo_profile};
use verify_store::formal::{FormalSpecEntry, parse_alloy_receipt, spec_matches_diff};
use verify_store::hermetic::build_bwrap_args;
use verify_store::offload::{
    REMOTE_PATH_EXPORT, parse_tailscale_macos_peers, read_offload_config, remote_mutation_shell,
};
use verify_store::replay::{normalize_replay_output, run_replay_gate};
use verify_store::repo_id::{canonicalize_remote_url, repo_id_for};
use verify_store::rule_evals::{evaluate_ab_regression, is_rule_or_skill_file, run_rule_eval_gate};
use verify_store::tools::{AST_GREP, CARGO_ANNEAL, EVERYSTATE, OASDIFF, SKYLOS, resolve_with};

fn git(cwd: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(cwd)
        .status()
        .expect("spawn git");
    assert!(status.success(), "git {args:?} failed");
}

#[test]
fn canonicalize_remote_url_normalizes_https_ssh_scp_and_port() {
    let expected = "github.com/org/ultron-rs";
    assert_eq!(
        canonicalize_remote_url("https://github.com/Org/ultron-rs.git"),
        expected
    );
    assert_eq!(canonicalize_remote_url("git@github.com:org/ultron-rs.git"), expected);
    assert_eq!(
        canonicalize_remote_url("ssh://git@github.com:22/org/ultron-rs/"),
        expected
    );
    assert_eq!(
        canonicalize_remote_url("https://user@github.com/org/ultron-rs"),
        expected
    );
}

#[test]
fn worktrees_share_same_repo_id_and_store_layout() {
    let main_repo = tempfile::tempdir().unwrap();
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_dir = wt_parent.path().join("linked-wt");
    let store_base = tempfile::tempdir().unwrap();

    git(main_repo.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(
        main_repo.path().join("Cargo.toml"),
        "[package]\nname=\"demo\"\n[[bin]]\nname=\"demo\"\n",
    )
    .unwrap();
    git(main_repo.path(), &["add", "."]);
    git(main_repo.path(), &["commit", "-qm", "init"]);
    git(
        main_repo.path(),
        &["remote", "add", "origin", "git@github.com:acme/demo.git"],
    );
    git(
        main_repo.path(),
        &["worktree", "add", "-q", "--detach", &wt_dir.to_string_lossy(), "HEAD"],
    );

    let id_main = repo_id_for(main_repo.path());
    let id_wt = repo_id_for(&wt_dir);
    assert!(id_main.ends_with(&id_wt[id_wt.len() - 12..]), "{id_main} vs {id_wt}");

    let store = VerifyStore::open_in(store_base.path(), main_repo.path()).unwrap();
    assert!(store.paths.formal_tla.is_dir());
    assert!(store.paths.formal_smt.is_dir());
    assert!(store.paths.formal_anneal.is_dir());
    assert!(store.paths.fuzz.is_dir());
    assert!(store.paths.mutants.is_dir());
    assert!(store.paths.codemods_rules.is_dir());
    assert!(store.paths.baselines.is_dir());
    assert!(store.paths.rule_evals.is_dir());
    assert!(store.paths.repo_json.is_file());
    assert_eq!(store.profile.languages, vec![Language::Rust]);
    assert_eq!(store.profile.archetypes, vec![Archetype::Cli]);
}

#[test]
fn detect_repo_profile_identifies_frontend_and_backend() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        r#"{"dependencies":{"react":"19.0.0","express":"5.0.0"}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("pyproject.toml"),
        "[project]\ndependencies = [\"fastapi\"]\n",
    )
    .unwrap();
    let profile = detect_repo_profile(dir.path(), "app-123");
    assert!(profile.languages.contains(&Language::TypeScript));
    assert!(profile.languages.contains(&Language::Python));
    assert!(profile.archetypes.contains(&Archetype::Frontend));
    assert!(profile.archetypes.contains(&Archetype::Backend));
}

#[test]
fn tool_resolver_prefers_path_then_mise_uvx_npx() {
    let direct = resolve_with(&AST_GREP, |bin| (bin == "ast-grep").then(|| "/usr/bin/ast-grep".into())).unwrap();
    assert_eq!(direct.program, "/usr/bin/ast-grep");
    assert!(direct.prefix_args.is_empty());

    let via_mise = resolve_with(&AST_GREP, |bin| (bin == "mise").then(|| "/usr/bin/mise".into())).unwrap();
    assert_eq!(via_mise.program, "/usr/bin/mise");
    assert_eq!(
        via_mise.prefix_args,
        vec!["exec", "aqua:ast-grep/ast-grep", "--", "ast-grep"]
    );

    let via_uvx = resolve_with(&SKYLOS, |bin| (bin == "uvx").then(|| "/usr/bin/uvx".into())).unwrap();
    assert_eq!(via_uvx.program, "/usr/bin/uvx");
    assert_eq!(via_uvx.prefix_args, vec!["--from", "skylos", "skylos"]);

    let via_npx = resolve_with(&EVERYSTATE, |bin| (bin == "npx").then(|| "/usr/bin/npx".into())).unwrap();
    assert_eq!(via_npx.program, "/usr/bin/npx");
    assert_eq!(via_npx.prefix_args, vec!["--yes", "everystate@0.3.1"]);

    let anneal_mise = resolve_with(&CARGO_ANNEAL, |bin| (bin == "mise").then(|| "/usr/bin/mise".into())).unwrap();
    assert_eq!(anneal_mise.program, "/usr/bin/mise");
    assert_eq!(
        anneal_mise.prefix_args,
        vec!["exec", "cargo:cargo-anneal", "--", "cargo-anneal"]
    );
}

#[test]
fn deadcode_ratchet_blocks_net_new_and_prunes_resolved() {
    let baseline: BTreeSet<String> = ["a", "b"].into_iter().map(String::from).collect();
    let current: BTreeSet<String> = ["b", "c"].into_iter().map(String::from).collect();
    let (net_new, updated, resolved) = ratchet_symbols(&baseline, &current);
    assert_eq!(net_new, vec!["c"]);
    assert_eq!(resolved, 1);
    assert_eq!(updated, ["b"].into_iter().map(String::from).collect());
}

#[test]
fn ast_grep_json_splits_errors_and_warnings() {
    let sample = r#"[
        {"file":"src/a.ts","range":{"start":{"line":4}},"ruleId":"no-any","message":"avoid any","severity":"error"},
        {"file":"src/b.ts","range":{"start":{"line":1}},"ruleId":"prefer-const","message":"use const","severity":"warning"}
    ]"#;
    let (blocking, warnings) = parse_ast_grep_json(sample);
    assert_eq!(blocking.len(), 1);
    assert!(blocking[0].contains("src/a.ts:5"));
    assert_eq!(warnings.len(), 1);
}

#[test]
fn formal_spec_diff_matching_and_rule_eval_frontmatter() {
    let entry = FormalSpecEntry {
        name: "leases".into(),
        tool: "tla".into(),
        path: "tla/leases.tla".into(),
        config: None,
        harness: None,
        trace: None,
        watch_prefixes: vec!["crates/host/".into()],
    };
    assert!(spec_matches_diff(&entry, &["crates/host/src/leases.rs".into()]));
    assert!(!spec_matches_diff(&entry, &["crates/tui/src/lib.rs".into()]));

    assert!(is_rule_or_skill_file("AGENTS.md"));
    assert!(is_rule_or_skill_file(".agents/skills/foo/SKILL.md"));
    assert!(!is_rule_or_skill_file("src/main.rs"));

    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join(".agents/skills/demo")).unwrap();
    std::fs::write(
        repo.path().join(".agents/skills/demo/SKILL.md"),
        "# Missing frontmatter\n",
    )
    .unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let res = run_rule_eval_gate(
        repo.path(),
        &store.paths,
        "HEAD~1",
        &[".agents/skills/demo/SKILL.md".into()],
    );
    assert_eq!(res.blocking.len(), 1);
    assert!(res.blocking[0].contains("missing required YAML frontmatter"));
}

#[test]
fn tailscale_status_extracts_online_macos_peers_only() {
    let status = r#"{
        "Peer": {
            "k1": {"Online": true, "OS": "macOS", "DNSName": "mac-mini-1.tailnet.ts.net.", "TailscaleIPs": ["100.64.0.1"]},
            "k2": {"Online": false, "OS": "macOS", "DNSName": "mac-mini-offline.tailnet.ts.net.", "TailscaleIPs": ["100.64.0.2"]},
            "k3": {"Online": true, "OS": "linux", "DNSName": "devbox.tailnet.ts.net.", "TailscaleIPs": ["100.64.0.3"]},
            "k4": {"Online": true, "OS": "macOS", "DNSName": "", "TailscaleIPs": ["fd7a::1", "100.64.0.4"]}
        }
    }"#;
    let peers = parse_tailscale_macos_peers(status);
    assert_eq!(peers, vec!["100.64.0.4", "mac-mini-1.tailnet.ts.net"]);

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("offload.json");
    std::fs::write(&cfg, r#"{"hosts": ["mac-mini", "mac-mini-2"]}"#).unwrap();
    assert_eq!(read_offload_config(&cfg), vec!["mac-mini", "mac-mini-2"]);
}

#[test]
fn remote_mutation_bootstraps_path_and_supports_elixir() {
    let rust_cmd = remote_mutation_shell(Language::Rust, "HEAD~1", &["src/lib.rs".into()]).unwrap();
    assert!(rust_cmd.contains(REMOTE_PATH_EXPORT));
    assert!(rust_cmd.contains("mise exec cargo:cargo-mutants"));

    let ex_cmd = remote_mutation_shell(
        Language::Elixir,
        "HEAD~1",
        &["lib/app/auth.ex".into(), "test/auth_test.exs".into()],
    )
    .unwrap();
    assert!(ex_cmd.contains("mix muzak --only lib/app/auth.ex"));
    assert!(!ex_cmd.contains("test/auth_test.exs"));
}

#[test]
fn alloy_receipt_and_elixir_deadcode_parsers() {
    let clean = r#"{"commands":{"check_safe":{"check":true,"solution":[]}}}"#;
    assert!(parse_alloy_receipt(clean).is_ok());

    let broken = r#"{"commands":{"check_safe":{"check":true,"solution":[{"atoms":1}]}}}"#;
    assert!(parse_alloy_receipt(broken).unwrap_err().contains("check_safe"));

    let unused = parse_elixir_unused("* foo (unused)\n", "lib/app.ex:10: App.dead/0\n");
    assert!(unused.contains("mix:unused-dep:foo"));
    assert!(unused.contains("mix:xref:lib/app.ex:10: App.dead/0"));
}

#[test]
fn contracts_replay_hermetic_and_ab_evals() {
    assert!(is_openapi_spec("api/openapi.yaml"));
    assert!(is_openapi_spec("docs/swagger.json"));
    assert!(!is_openapi_spec("src/openapi.rs"));

    let oasdiff_mise = resolve_with(&OASDIFF, |bin| (bin == "mise").then(|| "/usr/bin/mise".into())).unwrap();
    assert_eq!(
        oasdiff_mise.prefix_args,
        vec!["exec", "go:github.com/tufin/oasdiff", "--", "oasdiff"]
    );

    let bwrap = build_bwrap_args(Path::new("/w/demo"), Path::new("/s/tmp"), "cargo test");
    assert!(bwrap.iter().any(|arg| arg == "--unshare-net"));
    assert!(
        bwrap.join(" ").contains("--bind /s/tmp /tmp"),
        "the host /tmp is hidden behind the scratch dir"
    );
    assert!(bwrap.join(" ").contains("--setenv TMPDIR /s/tmp"));
    assert!(bwrap.iter().any(|arg| arg == "--clearenv"));

    assert!(evaluate_ab_regression("t1", true, true).is_none());
    assert!(evaluate_ab_regression("t1", true, false).is_some());
    assert_eq!(normalize_replay_output("ok\r\n\n"), "ok");

    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    std::fs::write(store.paths.replay.join("ok.out"), "hello\n").unwrap();
    std::fs::write(
        store.paths.replay.join("manifest.toml"),
        "[[case]]\nname = \"echo\"\ncommand = \"printf 'hello\\\\n'\"\nexpected_stdout_file = \"ok.out\"\n",
    )
    .unwrap();
    let replay = run_replay_gate(repo.path(), &store.paths);
    assert!(replay.blocking.is_empty(), "{:?}", replay.blocking);
    assert_eq!(replay.passed, vec!["echo"]);
}
