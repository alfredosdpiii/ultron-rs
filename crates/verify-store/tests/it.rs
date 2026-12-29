#![allow(clippy::disallowed_methods, reason = "tests may use the system temp directory")]
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use verify_store::VerifyStore;
use verify_store::codemods::parse_ast_grep_json;
use verify_store::contracts::is_openapi_spec;
use verify_store::deadcode::{parse_elixir_unused, ratchet_symbols};
use verify_store::detect::{Archetype, Language, detect_repo_profile};
use verify_store::formal::{
    FormalSpecEntry, LynxInvocation, build_tla_py_args, build_tla_py_pythonpath, build_tla_ts_args,
    discover_unregistered_lynx, discover_unregistered_tla_py, discover_unregistered_tla_ts, find_venv_binary,
    parse_alloy_receipt, resolve_lynx_invocation, spec_matches_diff,
};
use verify_store::hermetic::build_bwrap_args;
use verify_store::offload::{
    REMOTE_PATH_EXPORT, parse_tailscale_macos_peers, read_offload_config, remote_mutation_shell,
};
use verify_store::pbt::{
    TearExitClass, discover_tear_targets, extract_replay_token, parse_tear_output, run_pbt_gate_with_resolver,
    run_tear_replay_with,
};
use verify_store::replay::{normalize_replay_output, run_replay_gate};
use verify_store::repo_id::{canonicalize_remote_url, repo_id_for};
use verify_store::rule_evals::{evaluate_ab_regression, is_rule_or_skill_file, run_rule_eval_gate};
use verify_store::tools::{
    AST_GREP, BOMBADIL, CARGO_ANNEAL, EVERYSTATE, OASDIFF, QUINT, ResolvedCommand, SKYLOS, TEAR, TLA_PY, TLA_TS,
    resolve_with,
};
use verify_store::ui_fuzz::{
    BombadilExitClass, UiFuzzDriver, UiFuzzRunRecord, UiFuzzTarget, build_shrink_args, build_test_args,
    classify_bombadil_exit as classify_bombadil_status, run_ui_fuzz_gate_with_resolver, run_ui_fuzz_reproduce_with,
    run_ui_fuzz_shrink_with, shrunk_trace_path_for, trace_path_for,
};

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
    assert_eq!(
        id_main, id_wt,
        "linked worktree must share exact repo_id with main checkout"
    );
    assert!(
        id_main.starts_with("demo-"),
        "expected canonical remote slug `demo-`, got {id_main}"
    );

    // Remote-less local git repos must also share an identical repo_id across linked worktrees.
    let local_main = tempfile::tempdir().unwrap();
    let local_wt_parent = tempfile::tempdir().unwrap();
    let local_wt = local_wt_parent.path().join("other-worktree-name");
    git(local_main.path(), &["init", "-q", "-b", "main"]);
    std::fs::write(local_main.path().join("README.md"), "hi\n").unwrap();
    git(local_main.path(), &["add", "."]);
    git(local_main.path(), &["commit", "-qm", "init"]);
    git(
        local_main.path(),
        &["worktree", "add", "-q", "--detach", &local_wt.to_string_lossy(), "HEAD"],
    );
    assert_eq!(repo_id_for(local_main.path()), repo_id_for(&local_wt));

    let store = VerifyStore::open_in(store_base.path(), main_repo.path()).unwrap();
    assert!(store.paths.formal_tla.is_dir());
    assert!(store.paths.formal_tla_ts.is_dir());
    assert!(store.paths.formal_tla_py.is_dir());
    assert!(store.paths.formal_quint.is_dir());
    assert!(store.paths.formal_lynx.is_dir());
    assert!(store.paths.formal_smt.is_dir());
    let quint_resolved = resolve_with(&QUINT, |bin| (bin == "npx").then(|| "/usr/bin/npx".to_string())).unwrap();
    assert_eq!(
        quint_resolved,
        ResolvedCommand {
            program: "/usr/bin/npx".to_string(),
            prefix_args: vec!["--yes".to_string(), "@informalsystems/quint".to_string()],
        }
    );

    // Verify formal/manifest.toml parses and dispatches `tool = "quint"` with an invariant.
    std::fs::write(
        store.paths.formal_quint.join("counter.qnt"),
        "module counter {\n  var n: int\n  action init = { n' = 0 }\n  action step = { n' = n + 1 }\n  val non_neg = n >= 0\n}\n",
    )
    .unwrap();
    std::fs::write(
        &store.paths.formal_manifest,
        "[[spec]]\nname = \"counter\"\ntool = \"quint\"\npath = \"quint/counter.qnt\"\ninvariant = \"non_neg\"\nwatch_prefixes = [\"src/\"]\n",
    )
    .unwrap();
    if verify_store::tools::find_mise_node_binary("quint").is_some() || verify_store::tools::on_path("quint").is_some()
    {
        let out = verify_store::formal::run_formal_gate(main_repo.path(), &store.paths, &["src/lib.rs".to_string()]);
        assert!(out.blocking.is_empty(), "quint formal gate failed: {:?}", out.blocking);
        assert_eq!(out.passed, vec!["counter".to_string()]);
    }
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
        invariant: None,
        watch_prefixes: vec!["crates/host/".into()],
        args: Vec::new(),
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

#[cfg(unix)]
fn write_fake_tear_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

#[test]
fn tear_tool_spec_and_store_layout() {
    let direct = resolve_with(&TEAR, |bin| (bin == "tear").then(|| "/usr/local/bin/tear".into())).unwrap();
    assert_eq!(direct.program, "/usr/local/bin/tear");
    assert!(direct.prefix_args.is_empty());

    let npx = resolve_with(&TEAR, |bin| (bin == "npx").then(|| "/usr/bin/npx".into())).unwrap();
    assert_eq!(npx.program, "/usr/bin/npx");
    assert_eq!(npx.prefix_args, vec!["--yes", "@anomaly/tear"]);

    assert!(resolve_with(&TEAR, |_| None).is_none());

    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    assert_eq!(store.paths.pbt_tear, store.paths.pbt.join("tear"));
    assert!(
        store.paths.pbt_tear.is_dir(),
        "ensure_layout must create generative/pbt/tear"
    );
}

#[test]
fn tear_replay_token_and_output_parsing() {
    assert_eq!(
        extract_replay_token("replay: tear test queue.tear.ts --replay tpbt1_AbC123_-xyz --twice"),
        Some("tpbt1_AbC123_-xyz".to_string())
    );
    assert_eq!(
        extract_replay_token(r#"{"status":"fail","replayToken":"tpbt1_JSON_token-9"}"#),
        Some("tpbt1_JSON_token-9".to_string())
    );
    assert_eq!(extract_replay_token("tpbt1_ empty suffix"), None);
    assert_eq!(extract_replay_token("no token here"), None);

    assert_eq!(parse_tear_output(0, r#"{"passed":1}"#, ""), TearExitClass::Pass);

    let json_fail = r#"{"status":"fail","failure":"assert:claimed-once: t0 claimed twice","replay":"tpbt1_Tok123"}"#;
    match parse_tear_output(1, json_fail, "") {
        TearExitClass::Counterexample { replay_token, summary } => {
            assert_eq!(replay_token.as_deref(), Some("tpbt1_Tok123"));
            assert!(summary.contains("claimed-once"), "unexpected summary: {summary}");
        }
        other => panic!("expected Counterexample, got {other:?}"),
    }

    let text_fail = "FAIL test queue\nfailure: assert:count\nreplay: tear test q.tear.ts --replay tpbt1_TextTok\n";
    match parse_tear_output(1, text_fail, "") {
        TearExitClass::Counterexample { replay_token, summary } => {
            assert_eq!(replay_token.as_deref(), Some("tpbt1_TextTok"));
            assert!(
                summary.contains("FAIL") || summary.contains("assert:count"),
                "unexpected summary: {summary}"
            );
        }
        other => panic!("expected Counterexample, got {other:?}"),
    }

    match parse_tear_output(2, r#"{"message":"step budget exhausted"}"#, "") {
        TearExitClass::BoundedInconclusive { summary } => {
            assert!(
                summary.contains("step budget exhausted"),
                "unexpected summary: {summary}"
            );
        }
        other => panic!("expected BoundedInconclusive, got {other:?}"),
    }

    match parse_tear_output(3, "", "invalid flag --nope") {
        TearExitClass::InfraError { summary } => {
            assert!(summary.contains("invalid flag"), "unexpected summary: {summary}");
        }
        other => panic!("expected InfraError, got {other:?}"),
    }
}

#[test]
fn tear_target_discovery_finds_ts_and_rust_hosts() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();

    let queue = store.paths.pbt_tear.join("queue.tear.ts");
    let mesh = store.paths.pbt_tear.join("mesh.system.ts");
    let ts_dir = store.paths.pbt.join("ts");
    std::fs::create_dir_all(&ts_dir).unwrap();
    let cache_tear = ts_dir.join("cache.tear.ts");
    let helper_ts = ts_dir.join("helper.ts");

    std::fs::write(&queue, "export default {};").unwrap();
    std::fs::write(&mesh, "export default {};").unwrap();
    std::fs::write(&cache_tear, "export default {};").unwrap();
    std::fs::write(&helper_ts, "export const x = 1;").unwrap();

    let host_dir = store.paths.pbt_tear.join("counter-host");
    std::fs::create_dir_all(&host_dir).unwrap();
    std::fs::write(
        host_dir.join("Cargo.toml"),
        "[package]\nname = \"counter-host\"\nversion = \"0.1.0\"\n[dependencies]\ntear-host = \"0.1\"\n",
    )
    .unwrap();

    let pbt_only_dir = store.paths.pbt_tear.join("pbt-only");
    std::fs::create_dir_all(&pbt_only_dir).unwrap();
    std::fs::write(
        pbt_only_dir.join("Cargo.toml"),
        "[package]\nname = \"pbt-only\"\nversion = \"0.1.0\"\n[dev-dependencies]\ntear-pbt = \"0.1\"\n",
    )
    .unwrap();

    let targets = discover_tear_targets(&store.paths);
    assert!(targets.contains(&queue), "missing queue.tear.ts: {targets:?}");
    assert!(targets.contains(&mesh), "missing mesh.system.ts: {targets:?}");
    assert!(targets.contains(&cache_tear), "missing ts/cache.tear.ts: {targets:?}");
    assert!(targets.contains(&host_dir), "missing rust tear-host dir: {targets:?}");
    assert!(!targets.contains(&helper_ts), "helper.ts should not be discovered");
    assert!(
        !targets.contains(&pbt_only_dir),
        "tear-pbt-only crate is not a tear-host target"
    );
}

#[cfg(unix)]
#[test]
fn tear_pbt_gate_outcomes_and_replay() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();

    let target = store.paths.pbt_tear.join("queue.tear.ts");
    std::fs::write(&target, "export default {};").unwrap();

    let missing = run_pbt_gate_with_resolver(repo.path(), &store.paths, || None);
    assert!(
        missing.blocking.is_empty(),
        "missing tear must not block: {:?}",
        missing.blocking
    );
    assert!(
        missing.not_checked.iter().any(|m| m.contains("tear")),
        "expected tear in not_checked: {:?}",
        missing.not_checked
    );

    let pass_bin = write_fake_tear_script(
        bin_dir.path(),
        "tear-pass",
        r#"test -n "$TARGET_REPO_ROOT" && test -n "$PBT_FAILURE_DIR" && echo '{"status":"pass"}'"#,
    );
    let pass_cmd = ResolvedCommand {
        program: pass_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let passed = run_pbt_gate_with_resolver(repo.path(), &store.paths, || Some(pass_cmd.clone()));
    assert!(passed.blocking.is_empty(), "{:?}", passed.blocking);
    assert!(
        passed.passed.iter().any(|p| p.contains("queue.tear.ts")),
        "expected passed tear target: {:?}",
        passed.passed
    );

    let fail_bin = write_fake_tear_script(
        bin_dir.path(),
        "tear-fail",
        r#"echo '{"failure":"assert:claimed-once","replay":"tpbt1_FailTok_42"}'; exit 1"#,
    );
    let fail_cmd = ResolvedCommand {
        program: fail_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let failed = run_pbt_gate_with_resolver(repo.path(), &store.paths, || Some(fail_cmd));
    assert_eq!(failed.blocking.len(), 1, "{:?}", failed.blocking);
    let msg = &failed.blocking[0];
    assert!(msg.contains("tpbt1_FailTok_42"), "missing token in {msg}");
    assert!(
        msg.contains(&format!("tear test {} --replay tpbt1_FailTok_42", target.display())),
        "missing replay command in {msg}"
    );

    let inc_bin = write_fake_tear_script(
        bin_dir.path(),
        "tear-inc",
        r#"echo '{"message":"bounded search inconclusive"}'; exit 2"#,
    );
    let inc_cmd = ResolvedCommand {
        program: inc_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let inc = run_pbt_gate_with_resolver(repo.path(), &store.paths, || Some(inc_cmd));
    assert_eq!(inc.blocking.len(), 1);
    assert!(inc.blocking[0].contains("inconclusive"), "{:?}", inc.blocking);

    let err_bin = write_fake_tear_script(bin_dir.path(), "tear-err", r#"echo "bun runtime missing" >&2; exit 3"#);
    let err_cmd = ResolvedCommand {
        program: err_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let err = run_pbt_gate_with_resolver(repo.path(), &store.paths, || Some(err_cmd));
    assert_eq!(err.blocking.len(), 1);
    assert!(err.blocking[0].contains("bun runtime missing"), "{:?}", err.blocking);

    let replay_bin = write_fake_tear_script(
        bin_dir.path(),
        "tear-replay",
        r#"echo "args=$* root=$TARGET_REPO_ROOT""#,
    );
    let replay_cmd = ResolvedCommand {
        program: replay_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let out = run_tear_replay_with(&replay_cmd, repo.path(), &target, "tpbt1_Replay99").unwrap();
    assert!(out.contains("test "), "{out}");
    assert!(out.contains("--replay tpbt1_Replay99"), "{out}");
    assert!(out.contains(&repo.path().display().to_string()), "{out}");
}

#[test]
fn bombadil_layout_tool_resolution_and_exit_classification() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();

    assert!(store.paths.ui_fuzz.is_dir(), "ui_fuzz dir should exist");
    assert!(store.paths.ui_fuzz_specs.is_dir(), "ui_fuzz_specs dir should exist");
    assert!(store.paths.ui_fuzz_traces.is_dir(), "ui_fuzz_traces dir should exist");
    assert_eq!(store.paths.ui_fuzz_manifest, store.paths.ui_fuzz.join("manifest.toml"));

    let direct = resolve_with(&BOMBADIL, |bin| {
        (bin == "bombadil").then(|| "/usr/local/bin/bombadil".to_string())
    })
    .unwrap();
    assert_eq!(direct.program, "/usr/local/bin/bombadil");
    assert!(direct.prefix_args.is_empty());

    let npx = resolve_with(&BOMBADIL, |bin| (bin == "npx").then(|| "/usr/bin/npx".to_string())).unwrap();
    assert_eq!(npx.program, "/usr/bin/npx");
    assert_eq!(npx.prefix_args, vec!["--yes", "@antithesishq/bombadil"]);

    assert_eq!(classify_bombadil_status(Some(0), "", ""), BombadilExitClass::Pass);
    assert_eq!(
        classify_bombadil_status(Some(2), "step 4\nproperty failed: no-errors", ""),
        BombadilExitClass::Violation {
            summary: "property failed: no-errors".to_string()
        }
    );
    assert_eq!(
        classify_bombadil_status(Some(1), "", "chromium launch failed"),
        BombadilExitClass::Error {
            exit_code: 1,
            summary: "chromium launch failed".to_string()
        }
    );
    assert_eq!(
        classify_bombadil_status(None, "", ""),
        BombadilExitClass::Error {
            exit_code: 1,
            summary: "bombadil exited with code 1".to_string()
        }
    );
}

#[test]
fn bombadil_arg_construction_for_browser_and_terminal() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();

    let web_spec = store.paths.ui_fuzz_specs.join("web.ts");
    std::fs::write(&web_spec, "export const p = true;").unwrap();
    let web_target = UiFuzzTarget {
        name: "web-app".to_string(),
        driver: UiFuzzDriver::Browser,
        origin: Some("http://127.0.0.1:4173".to_string()),
        command: Vec::new(),
        spec: Some("web.ts".to_string()),
        headless: true,
        exit_on_violation: true,
        time_limit: Some("30s".to_string()),
        columns: None,
        rows: None,
        extra_args: vec!["--seed".to_string(), "7".to_string()],
        watch_prefixes: Vec::new(),
    };
    let trace = trace_path_for(&store.paths, "web-app");
    let shrunk = shrunk_trace_path_for(&store.paths, "web-app");

    let web_test = build_test_args(&web_target, &store.paths, &trace, None).unwrap();
    assert_eq!(
        web_test,
        vec![
            "browser",
            "test",
            "--headless",
            "--exit-on-violation",
            "--time-limit",
            "30s",
            "--output-path",
            &trace.display().to_string(),
            "--output-path-overwrite",
            "--seed",
            "7",
            "http://127.0.0.1:4173",
            &web_spec.display().to_string(),
        ]
    );

    let web_repro = build_test_args(&web_target, &store.paths, &trace, Some(&trace)).unwrap();
    assert_eq!(
        web_repro,
        vec![
            "browser",
            "test",
            "--headless",
            "--exit-on-violation",
            "--time-limit",
            "30s",
            "--reproduce",
            &trace.display().to_string(),
            "--seed",
            "7",
            "http://127.0.0.1:4173",
            &web_spec.display().to_string(),
        ]
    );

    let web_shrink = build_shrink_args(&web_target, &store.paths, &trace, &shrunk).unwrap();
    assert_eq!(
        web_shrink,
        vec![
            "browser",
            "shrink",
            "--headless",
            "--trace",
            &trace.display().to_string(),
            "--output-path",
            &shrunk.display().to_string(),
            "--output-path-overwrite",
            "--seed",
            "7",
            "http://127.0.0.1:4173",
            &web_spec.display().to_string(),
        ]
    );

    let tui_spec = store.paths.ui_fuzz_specs.join("tui.ts");
    std::fs::write(&tui_spec, "export const p = true;").unwrap();
    let tui_target = UiFuzzTarget {
        name: "cli-tui".to_string(),
        driver: UiFuzzDriver::Terminal,
        origin: None,
        command: vec!["./target/debug/app".to_string(), "--tui".to_string()],
        spec: Some("tui.ts".to_string()),
        headless: true,
        exit_on_violation: true,
        time_limit: Some("15s".to_string()),
        columns: Some(120),
        rows: Some(40),
        extra_args: Vec::new(),
        watch_prefixes: Vec::new(),
    };
    let tui_trace = trace_path_for(&store.paths, "cli-tui");
    let tui_shrunk = shrunk_trace_path_for(&store.paths, "cli-tui");

    let tui_test = build_test_args(&tui_target, &store.paths, &tui_trace, None).unwrap();
    assert_eq!(
        tui_test,
        vec![
            "terminal",
            "test",
            "--exit-on-violation",
            "--time-limit",
            "15s",
            "--output-path",
            &tui_trace.display().to_string(),
            "--output-path-overwrite",
            "--specification",
            &tui_spec.display().to_string(),
            "--columns",
            "120",
            "--rows",
            "40",
            "--",
            "./target/debug/app",
            "--tui",
        ]
    );

    let tui_shrink = build_shrink_args(&tui_target, &store.paths, &tui_trace, &tui_shrunk).unwrap();
    assert_eq!(
        tui_shrink,
        vec![
            "terminal",
            "shrink",
            "--trace",
            &tui_trace.display().to_string(),
            "--output-path",
            &tui_shrunk.display().to_string(),
            "--output-path-overwrite",
            "--specification",
            &tui_spec.display().to_string(),
            "--columns",
            "120",
            "--rows",
            "40",
            "--",
            "./target/debug/app",
            "--tui",
        ]
    );
}

#[cfg(unix)]
#[test]
fn bombadil_gate_watch_prefixes_latest_json_reproduce_and_shrink() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    let bin_dir = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();

    std::fs::write(store.paths.ui_fuzz_specs.join("web.ts"), "export const ok = true;").unwrap();
    std::fs::write(
        &store.paths.ui_fuzz_manifest,
        r#"
[[target]]
name = "web-ui"
driver = "browser"
origin = "http://127.0.0.1:4173"
spec = "specs/web.ts"
time_limit = "10s"
watch_prefixes = ["apps/web/"]

[[target]]
name = "tui-app"
driver = "terminal"
command = ["my-tui", "--demo"]
columns = 80
rows = 24
watch_prefixes = ["crates/tui/"]
"#,
    )
    .unwrap();

    let unrelated = vec!["README.md".to_string()];
    let skipped = run_ui_fuzz_gate_with_resolver(repo.path(), &store.paths, &unrelated, || None);
    assert!(skipped.blocking.is_empty());
    assert!(skipped.not_checked.is_empty());
    assert!(skipped.records.is_empty());

    let web_diff = vec!["apps/web/src/App.tsx".to_string()];
    let missing = run_ui_fuzz_gate_with_resolver(repo.path(), &store.paths, &web_diff, || None);
    assert!(missing.blocking.is_empty());
    assert!(
        missing.not_checked.iter().any(|m| m.contains("bombadil")),
        "expected bombadil in not_checked: {:?}",
        missing.not_checked
    );

    let pass_bin = write_fake_tear_script(
        bin_dir.path(),
        "bombadil-pass",
        r#"test -n "$TARGET_REPO_ROOT" || exit 9; echo "pass args=$*"; exit 0"#,
    );
    let pass_cmd = ResolvedCommand {
        program: pass_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let passed = run_ui_fuzz_gate_with_resolver(repo.path(), &store.paths, &web_diff, || Some(pass_cmd));
    assert!(passed.blocking.is_empty(), "{:?}", passed.blocking);
    assert_eq!(passed.passed, vec!["web-ui"]);
    assert_eq!(passed.records.len(), 1);
    assert_eq!(passed.records[0].status, "pass");
    assert!(passed.records[0].reproduce_cmd.contains("bombadil browser test"));
    assert!(passed.records[0].reproduce_cmd.contains("--reproduce"));
    assert!(passed.records[0].shrink_cmd.contains("bombadil browser shrink"));
    assert!(passed.records[0].inspect_cmd.contains("bombadil browser inspect"));

    let latest_raw = std::fs::read_to_string(store.paths.ui_fuzz_traces.join("latest.json")).unwrap();
    let latest: Vec<UiFuzzRunRecord> = serde_json::from_str(&latest_raw).unwrap();
    assert_eq!(latest.len(), 1);
    assert_eq!(latest[0].name, "web-ui");

    let viol_bin = write_fake_tear_script(
        bin_dir.path(),
        "bombadil-viol",
        r#"
prev=""
for a in "$@"; do
  if [ "$prev" = "--output-path" ]; then
    printf "FAKE_TRACE" > "$a"
  fi
  prev="$a"
done
echo "violation: button became unresponsive" >&2
exit 2
"#,
    );
    let viol_cmd = ResolvedCommand {
        program: viol_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let tui_diff = vec!["crates/tui/src/main.rs".to_string()];
    let violated = run_ui_fuzz_gate_with_resolver(repo.path(), &store.paths, &tui_diff, || Some(viol_cmd));
    assert_eq!(violated.blocking.len(), 1, "{:?}", violated.blocking);
    assert!(violated.blocking[0].contains("violation"));
    assert!(violated.blocking[0].contains("--reproduce"));
    assert!(violated.blocking[0].contains("shrink"));
    assert_eq!(violated.records[0].status, "violation");
    assert_eq!(violated.records[0].exit_code, 2);
    assert!(violated.records[0].inspect_cmd.contains("bombadil trace --screen"));
    let tui_trace = trace_path_for(&store.paths, "tui-app");
    assert!(tui_trace.is_file(), "fake bombadil should have written trace file");

    let err_bin = write_fake_tear_script(bin_dir.path(), "bombadil-err", r#"echo "driver crash" >&2; exit 1"#);
    let err_cmd = ResolvedCommand {
        program: err_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let errored = run_ui_fuzz_gate_with_resolver(repo.path(), &store.paths, &tui_diff, || Some(err_cmd));
    assert_eq!(errored.blocking.len(), 1);
    assert!(errored.blocking[0].contains("error exit 1"));
    assert_eq!(errored.records[0].status, "error");

    let repro_bin = write_fake_tear_script(
        bin_dir.path(),
        "bombadil-repro",
        r#"echo "repro args=$* root=$TARGET_REPO_ROOT"; exit 0"#,
    );
    let repro_cmd = ResolvedCommand {
        program: repro_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let repro_out = run_ui_fuzz_reproduce_with(&repro_cmd, repo.path(), &store.paths, "tui-app", None).unwrap();
    assert!(repro_out.contains("terminal test"), "{repro_out}");
    assert!(repro_out.contains("--reproduce"), "{repro_out}");
    assert!(repro_out.contains(&repo.path().display().to_string()), "{repro_out}");

    let shrink_bin = write_fake_tear_script(
        bin_dir.path(),
        "bombadil-shrink",
        r#"
prev=""
for a in "$@"; do
  if [ "$prev" = "--output-path" ]; then
    printf "SHRUNK_TRACE" > "$a"
  fi
  prev="$a"
done
exit 0
"#,
    );
    let shrink_cmd = ResolvedCommand {
        program: shrink_bin.to_string_lossy().into_owned(),
        prefix_args: Vec::new(),
    };
    let shrunk_path = run_ui_fuzz_shrink_with(&shrink_cmd, repo.path(), &store.paths, "tui-app", None).unwrap();
    assert_eq!(shrunk_path, shrunk_trace_path_for(&store.paths, "tui-app"));
    assert_eq!(std::fs::read_to_string(&shrunk_path).unwrap(), "SHRUNK_TRACE");
}

#[test]
fn tla_ts_and_lynx_formal_verification_support() {
    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("mix.exs"),
        "defmodule Demo.MixProject do\n  def deps, do: [{:phoenix, \"~> 1.7\"}, {:phoenix_live_view, \"~> 1.0\"}]\nend\n",
    )
    .unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    assert_eq!(store.profile.languages, vec![Language::Elixir]);
    assert_eq!(store.profile.archetypes, vec![Archetype::Frontend, Archetype::Backend]);
    assert!(store.paths.formal_tla_ts.is_dir());
    assert!(store.paths.formal_lynx.is_dir());

    // TLA-ts tool resolution + CLI arg construction
    let tla_resolved = resolve_with(&TLA_TS, |bin| (bin == "npx").then(|| "/usr/bin/npx".to_string())).unwrap();
    assert_eq!(
        tla_resolved,
        ResolvedCommand {
            program: "/usr/bin/npx".to_string(),
            prefix_args: vec!["--yes".to_string(), "tla".to_string()],
        }
    );
    let ts_spec = store.paths.formal_tla_ts.join("bank.tla.ts");
    let ts_cfg = store.paths.formal_tla_ts.join("bank.cfg");
    let meta = store.paths.cache.join("tla-ts");
    assert_eq!(
        build_tla_ts_args(&ts_spec, Some(&ts_cfg), Some("noOverdraft"), &meta),
        vec![
            "-deadlock".to_string(),
            "-metadir".to_string(),
            meta.to_string_lossy().to_string(),
            "-config".to_string(),
            ts_cfg.to_string_lossy().to_string(),
            "-inv".to_string(),
            "noOverdraft".to_string(),
            ts_spec.to_string_lossy().to_string(),
        ]
    );

    // Lynx invocation modes: external Mix harness dir, Mix.install .exs script, and repo-backed .exs / dir
    let ext_mix = store.paths.formal_lynx.join("ledger");
    std::fs::create_dir_all(&ext_mix).unwrap();
    std::fs::write(ext_mix.join("mix.exs"), "defmodule LedgerLaws.MixProject do end\n").unwrap();
    let ext_inv = resolve_lynx_invocation(&ext_mix, repo.path(), &store.paths.cache);
    assert_eq!(
        ext_inv,
        LynxInvocation {
            program: "mix",
            args: vec!["test".to_string(), "--only".to_string(), "laws".to_string()],
            workdir: ext_mix.clone(),
            build_root: Some(store.paths.cache.join("lynx").join("ledger")),
        }
    );

    let standalone_exs = store.paths.formal_lynx.join("sum_laws.exs");
    std::fs::write(&standalone_exs, "Mix.install([{:lynx, github: \"josevalim/lynx\"}])\n").unwrap();
    let standalone_inv = resolve_lynx_invocation(&standalone_exs, repo.path(), &store.paths.cache);
    assert_eq!(
        standalone_inv,
        LynxInvocation {
            program: "elixir",
            args: vec![standalone_exs.to_string_lossy().to_string()],
            workdir: repo.path().to_path_buf(),
            build_root: None,
        }
    );

    let repo_exs = store.paths.formal_lynx.join("plain_test.exs");
    std::fs::write(&repo_exs, "defmodule PlainLawsTest do use Lynx.Case end\n").unwrap();
    let repo_inv = resolve_lynx_invocation(&repo_exs, repo.path(), &store.paths.cache);
    assert_eq!(
        repo_inv,
        LynxInvocation {
            program: "mix",
            args: vec!["test".to_string(), repo_exs.to_string_lossy().to_string()],
            workdir: repo.path().to_path_buf(),
            build_root: None,
        }
    );

    // Auto-discovery finds unregistered formal/tla-ts/*.tla.ts and formal/lynx/ targets without duplicating manifest entries
    std::fs::write(&ts_spec, "export const ok = () => true;\n").unwrap();
    std::fs::write(store.paths.formal_tla_ts.join("notes.ts"), "export const x = 1;\n").unwrap();
    let mut reg = BTreeSet::new();
    assert_eq!(discover_unregistered_tla_ts(&store.paths, &reg), vec![ts_spec.clone()]);
    assert_eq!(
        discover_unregistered_lynx(&store.paths, &reg),
        vec![ext_mix.clone(), repo_exs.clone(), standalone_exs.clone()]
    );
    reg.insert(ts_spec);
    reg.insert(ext_mix);
    assert!(discover_unregistered_tla_ts(&store.paths, &reg).is_empty());
    assert_eq!(
        discover_unregistered_lynx(&store.paths, &reg),
        vec![repo_exs, standalone_exs]
    );

    // Unrelated diff (e.g. README.md) does not trigger TS or Elixir drop-in formal targets
    let unrelated = verify_store::formal::run_formal_gate(repo.path(), &store.paths, &["README.md".to_string()]);
    assert!(unrelated.blocking.is_empty());
    assert!(unrelated.passed.is_empty());
}

#[test]
fn tla_py_resolution_args_pythonpath_and_discovery() {
    let direct = resolve_with(&TLA_PY, |bin| (bin == "tla-py").then(|| "/opt/bin/tla-py".to_string())).unwrap();
    assert_eq!(
        direct,
        ResolvedCommand {
            program: "/opt/bin/tla-py".to_string(),
            prefix_args: Vec::new(),
        }
    );
    let via_uvx = resolve_with(&TLA_PY, |bin| (bin == "uvx").then(|| "/usr/bin/uvx".to_string())).unwrap();
    assert_eq!(
        via_uvx,
        ResolvedCommand {
            program: "/usr/bin/uvx".to_string(),
            prefix_args: ["--from", "tla-python", "tla-py"].map(String::from).to_vec(),
        }
    );

    let py = Path::new("/store/formal/tla-py/bank.py");
    let tla = Path::new("/store/formal/tla/bank.tla");
    let cfg = Path::new("/store/formal/tla/bank.cfg");
    let extra = vec!["--crashes".to_string(), "1".to_string()];
    assert_eq!(
        build_tla_py_args(py, Some(cfg), &extra),
        vec![
            "--crashes".to_string(),
            "1".to_string(),
            py.to_string_lossy().to_string()
        ]
    );
    assert_eq!(
        build_tla_py_args(tla, Some(cfg), &[]),
        vec![
            "-config".to_string(),
            cfg.to_string_lossy().to_string(),
            tla.to_string_lossy().to_string()
        ]
    );

    let repo = tempfile::tempdir().unwrap();
    assert_eq!(find_venv_binary(repo.path(), "tla-py"), None);
    let plain = repo.path().join("venv/bin");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("tla-py"), "").unwrap();
    assert_eq!(find_venv_binary(repo.path(), "tla-py"), Some(plain.join("tla-py")));
    let dotted = repo.path().join(".venv/bin");
    std::fs::create_dir_all(&dotted).unwrap();
    std::fs::write(dotted.join("tla-py"), "").unwrap();
    assert_eq!(find_venv_binary(repo.path(), "tla-py"), Some(dotted.join("tla-py")));

    let spec = repo.path().join("store/bank.py");
    let existing = std::env::join_paths([Path::new("/already"), repo.path()]).unwrap();
    let without_src = build_tla_py_pythonpath(repo.path(), &spec, Some(&existing));
    assert_eq!(
        std::env::split_paths(&without_src).collect::<Vec<_>>(),
        vec![repo.path().to_path_buf(), repo.path().join("store"), "/already".into()]
    );
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    let with_src = build_tla_py_pythonpath(repo.path(), &spec, None);
    assert_eq!(
        std::env::split_paths(&with_src).collect::<Vec<_>>(),
        vec![
            repo.path().to_path_buf(),
            repo.path().join("src"),
            repo.path().join("store")
        ]
    );

    let store_base = tempfile::tempdir().unwrap();
    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let dir = &store.paths.formal_tla_py;
    for name in ["bank.py", "lock.tla.py", "_helpers.py", "__init__.py", "notes.txt"] {
        std::fs::write(dir.join(name), "").unwrap();
    }
    let mut registered = BTreeSet::new();
    assert_eq!(
        discover_unregistered_tla_py(&store.paths, &registered),
        vec![dir.join("bank.py"), dir.join("lock.tla.py")]
    );
    registered.insert(dir.join("bank.py"));
    assert_eq!(
        discover_unregistered_tla_py(&store.paths, &registered),
        vec![dir.join("lock.tla.py")]
    );
}

#[cfg(unix)]
#[test]
fn tla_py_gate_runs_venv_binary_with_environment_and_blocks_violations() {
    use std::os::unix::fs::PermissionsExt;

    let repo = tempfile::tempdir().unwrap();
    let store_base = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    let bin_dir = repo.path().join(".venv/bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let log = store_base.path().join("tla-py.log");
    let fake = bin_dir.join("tla-py");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s|%s\\n' \"$TARGET_REPO_ROOT\" \"$PYTHONPATH\" \"$NO_COLOR\" \"$*\" >> '{}'\nif grep -q VIOLATE \"$TARGET_REPO_ROOT/src/app.py\"; then echo 'invariant broken' >&2; exit 12; fi\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(repo.path().join("src/app.py"), "OK = True\n").unwrap();

    let store = VerifyStore::open_in(store_base.path(), repo.path()).unwrap();
    let spec = store.paths.formal_tla_py.join("bank.py");
    std::fs::write(&spec, "").unwrap();
    std::fs::write(
        &store.paths.formal_manifest,
        "[[spec]]\nname = \"bank-crash\"\ntool = \"tla-py\"\npath = \"tla-py/bank.py\"\nargs = [\"--crashes\", \"1\"]\nwatch_prefixes = [\"src/\"]\n",
    )
    .unwrap();

    let unrelated = verify_store::formal::run_formal_gate(repo.path(), &store.paths, &["README.md".to_string()]);
    assert!(unrelated.blocking.is_empty() && unrelated.passed.is_empty());
    assert!(!log.exists(), "tla-py must not run for unrelated diffs");

    let outcome = verify_store::formal::run_formal_gate(repo.path(), &store.paths, &["src/app.py".to_string()]);
    assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
    assert_eq!(outcome.passed, vec!["bank-crash".to_string()]);
    let logged = std::fs::read_to_string(&log).unwrap();
    let fields: Vec<&str> = logged.trim().split('|').collect();
    assert_eq!(fields[0], repo.path().to_string_lossy());
    assert!(fields[1].starts_with(&format!("{}:{}/src", repo.path().display(), repo.path().display())));
    assert_eq!(fields[2], "1");
    assert_eq!(fields[3], format!("--crashes 1 {}", spec.display()));

    std::fs::write(repo.path().join("src/app.py"), "VIOLATE = True\n").unwrap();
    let broken = verify_store::formal::run_formal_gate(repo.path(), &store.paths, &["src/app.py".to_string()]);
    assert!(broken.passed.is_empty());
    assert_eq!(broken.blocking.len(), 1);
    assert!(
        broken.blocking[0].contains("tla-py exited 12 (invariant broken)"),
        "{:?}",
        broken.blocking
    );
}

/// Another test thread forking while a script is open for writing makes its first exec fail with ETXTBSY.
#[cfg(unix)]
fn wait_until_executable(script: &Path) {
    for _ in 0..200_000 {
        match Command::new(script).arg("-c").output() {
            Err(err) if err.raw_os_error() == Some(26) => std::thread::yield_now(),
            _ => return,
        }
    }
    panic!("{} stayed busy", script.display());
}

#[path = "gate_setup.rs"]
mod gate_setup;

#[path = "deadcode_gate.rs"]
mod deadcode_gate;

#[cfg(unix)]
mod hermetic_ci {
    use super::git;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use verify_store::VerifyStore;
    use verify_store::hermetic::{HermeticCiOutcome, run_hermetic_ci};

    fn write_exe(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn write_workflow(repo: &Path, name: &str, yaml: &str) {
        let dir = repo.join(".github/workflows");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(name), yaml).unwrap();
    }

    fn run(repo: &Path) -> HermeticCiOutcome {
        let base = tempfile::tempdir().unwrap();
        let store = VerifyStore::open_in(base.path(), repo).unwrap();
        run_hermetic_ci(repo, &store.paths)
    }

    fn not_checked_has(outcome: &HermeticCiOutcome, needle: &str) -> bool {
        outcome.not_checked.iter().any(|entry| entry.contains(needle))
    }

    #[test]
    fn default_working_directory_is_the_step_cwd() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("subpkg")).unwrap();
        write_exe(&repo.path().join("subpkg/.venv/bin/ruff"), "pwd > ran_in.txt");
        write_workflow(
            repo.path(),
            "ci.yml",
            "on: push\ndefaults:\n  run:\n    working-directory: subpkg\njobs:\n  lint:\n    steps:\n      - run: ruff check .\n",
        );
        let outcome = run(repo.path());
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert_eq!(outcome.passed.len(), 1, "{outcome:?}");
        let ran_in = std::fs::read_to_string(repo.path().join("subpkg/ran_in.txt")).expect("step ran in subpkg");
        assert!(ran_in.trim_end().ends_with("subpkg"), "{ran_in}");
        assert!(!repo.path().join("ran_in.txt").exists(), "nothing ran at the repo root");
    }

    #[test]
    fn unsafe_working_directories_are_not_checked() {
        let repo = tempfile::tempdir().unwrap();
        for (i, wd) in ["../outside", "${{ matrix.dir }}", "missing"].into_iter().enumerate() {
            write_workflow(
                repo.path(),
                &format!("w{i}.yml"),
                &format!(
                    "on: push\njobs:\n  j:\n    steps:\n      - run: ruff check .\n        working-directory: \"{wd}\"\n"
                ),
            );
        }
        let outcome = run(repo.path());
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert!(outcome.passed.is_empty(), "{:?}", outcome.passed);
        assert_eq!(outcome.not_checked.len(), 3, "{:?}", outcome.not_checked);
    }

    #[test]
    fn npm_without_node_modules_or_script_is_not_checked() {
        let repo = tempfile::tempdir().unwrap();
        let bare = repo.path().join("bare");
        let noscript = repo.path().join("noscript");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(noscript.join("node_modules")).unwrap();
        std::fs::write(bare.join("package.json"), r#"{"scripts":{"test":"vitest"}}"#).unwrap();
        std::fs::write(noscript.join("package.json"), r#"{"scripts":{"build":"tsc"}}"#).unwrap();
        for dir in ["bare", "noscript"] {
            write_workflow(
                repo.path(),
                &format!("{dir}.yml"),
                &format!(
                    "on: push\njobs:\n  j:\n    steps:\n      - run: npm test\n        working-directory: {dir}\n"
                ),
            );
        }
        let outcome = run(repo.path());
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert!(not_checked_has(&outcome, "node_modules"), "{:?}", outcome.not_checked);
        assert!(
            not_checked_has(&outcome, "no `test` script"),
            "{:?}",
            outcome.not_checked
        );
    }

    #[test]
    fn project_venv_tool_beats_global_path_in_a_linked_worktree() {
        let main = tempfile::tempdir().unwrap();
        let main_root = main.path().join("main");
        std::fs::create_dir_all(main_root.join("backend")).unwrap();
        git(&main_root, &["init", "-q"]);
        std::fs::write(main_root.join("backend/pyproject.toml"), "").unwrap();
        write_workflow(
            &main_root,
            "ci.yml",
            "on: push\njobs:\n  j:\n    steps:\n      - run: ruff check .\n        working-directory: backend\n",
        );
        git(&main_root, &["add", "."]);
        git(&main_root, &["commit", "-q", "-m", "init"]);
        write_exe(&main_root.join("backend/.venv/bin/ruff"), "echo main > venv_ran.txt");
        let linked: PathBuf = main.path().join("linked");
        git(
            &main_root,
            &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "feature"],
        );

        let direct = run(&main_root);
        assert_eq!(direct.passed.len(), 1, "{direct:?}");
        assert!(main_root.join("backend/venv_ran.txt").exists());

        let outcome = run(&linked);
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert_eq!(outcome.passed.len(), 1, "{outcome:?}");
        assert!(
            linked.join("backend/venv_ran.txt").exists(),
            "main checkout's venv ruff ran in the worktree"
        );
    }

    #[test]
    fn path_argument_ancestor_venv_passes_in_a_linked_worktree() {
        let main = tempfile::tempdir().unwrap();
        let main_root = main.path().join("main");
        std::fs::create_dir_all(main_root.join("backend")).unwrap();
        git(&main_root, &["init", "-q"]);
        std::fs::write(main_root.join("backend/pyproject.toml"), "").unwrap();
        write_workflow(
            &main_root,
            "ci.yml",
            "on: push\njobs:\n  j:\n    steps:\n      - run: pip install ruff==0.9.4\n      - run: ruff check backend/\n",
        );
        git(&main_root, &["add", "."]);
        git(&main_root, &["commit", "-q", "-m", "init"]);
        write_exe(
            &main_root.join("backend/.venv/bin/ruff"),
            "if [ \"$1\" = --version ]; then echo 'ruff 0.9.4'; fi",
        );
        let linked: PathBuf = main.path().join("linked");
        git(
            &main_root,
            &["worktree", "add", "-q", linked.to_str().unwrap(), "-b", "feature"],
        );
        let outcome = run(&linked);
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert!(outcome.not_checked.is_empty(), "{:?}", outcome.not_checked);
        assert_eq!(outcome.passed.len(), 1, "{outcome:?}");
    }

    #[test]
    fn symlink_escaping_the_repo_is_not_checked() {
        let outside = tempfile::tempdir().unwrap();
        write_exe(&outside.path().join(".venv/bin/ruff"), "touch ran_outside.txt");
        let repo = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), repo.path().join("escape")).unwrap();
        write_workflow(
            repo.path(),
            "ci.yml",
            "on: push\njobs:\n  j:\n    steps:\n      - run: ruff check .\n        working-directory: escape\n",
        );
        let outcome = run(repo.path());
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert!(outcome.passed.is_empty(), "{:?}", outcome.passed);
        assert!(
            not_checked_has(&outcome, "outside the repository"),
            "{:?}",
            outcome.not_checked
        );
        assert!(!outside.path().join("ran_outside.txt").exists());
    }

    #[test]
    fn pinned_version_mismatch_is_not_checked() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("backend")).unwrap();
        write_exe(
            &repo.path().join("backend/.venv/bin/ruff"),
            "if [ \"$1\" = --version ]; then echo 'ruff 0.15.2'; else touch ran.txt; fi",
        );
        write_workflow(
            repo.path(),
            "ci.yml",
            "on: push\njobs:\n  j:\n    steps:\n      - run: pip install ruff==0.9.4\n      - run: ruff check .\n        working-directory: backend\n",
        );
        let outcome = run(repo.path());
        assert!(outcome.blocking.is_empty(), "{:?}", outcome.blocking);
        assert!(not_checked_has(&outcome, "ruff==0.9.4"), "{:?}", outcome.not_checked);
        assert!(!repo.path().join("backend/ran.txt").exists());
    }
}
