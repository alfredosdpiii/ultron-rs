//! Replays crates/review/fixtures/{settings,prepare,plan}.json, recorded from autoreview/config.ts, prepare.ts and
//! plan.ts (fixtures/generate.mjs), and requires identical outputs.

use crate::common::JsonIndexExt;
use std::collections::HashMap;
use std::path::Path;

use review::plan::{
    EngineFinding, EngineResult, LEVELS, PlanOptions, comment_marker, comment_text, decide_verdict_in, level_of,
    place_line, plan_review, rank_findings, severity_of, without_inline,
};
use review::plan::{Verdict, decide_verdict};
use review::prepare::{
    ToolchainEntry, describe_toolchain, detect_ecosystems, environment_hash, find_mise, toolchain_requests,
};
use review::settings::{
    AutoreviewSettings, Mise, ModelFallbacks, Stage, autoreview_paths, engine_settings, resolve_config, tests_eligible,
    thinking_default,
};
use ultron_json::JsonValue as Value;

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures").join(name);
    ultron_json::parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture json")
}

fn from<T: ultron_json::JsonDecode>(value: &Value) -> T {
    T::from_json(value).expect("fixture shape")
}

fn json<T: ultron_json::JsonEncode>(value: T) -> Value {
    value.to_json()
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

#[test]
fn review_settings_resolve_like_config_ts() {
    let fx = fixture("settings.json");
    let logo = fx.k("logo").as_str().expect("logo");
    for case in fx.k("settings").as_array().expect("settings") {
        let settings: AutoreviewSettings = from(&case.k("settings"));
        let f = &case.k("fallbacks");
        let available: Option<Vec<String>> = f.get("hasModel").map(from);
        let has = |model: &str| {
            available
                .as_ref()
                .is_some_and(|list| list.iter().any(|item| item == model))
        };
        let fallbacks = ModelFallbacks {
            review_model: text(&f.k("reviewModel")),
            frame_model: text(&f.k("rlm").k("frameModel")),
            default_provider: text(&f.k("defaultProvider")),
            default_model: text(&f.k("defaultModel")),
            has_model: available.is_some().then_some(&has as &dyn Fn(&str) -> bool),
        };
        let config = resolve_config(&settings, &fallbacks, logo);
        assert_eq!(json(&config), case.k("config"), "{}", case.k("settings"));
        assert_eq!(json(engine_settings(&config)), case.k("engine"), "{}", case.k("settings"));
        let eligible: Vec<bool> = [("o", true), ("O", false), ("acme", false), ("me", false)]
            .iter()
            .map(|(owner, push)| tests_eligible(&config, owner, *push))
            .collect();
        assert_eq!(json(eligible), case.k("eligible"), "{}", case.k("settings"));
    }
    for case in fx.k("thinking").as_array().expect("thinking") {
        let model = case.k("model").as_str();
        let levels: Vec<&str> = ["finders", "verifier", "investigators", "planner", "asks"]
            .iter()
            .map(|stage| thinking_default(Stage::parse(stage).expect("stage"), model))
            .collect();
        assert_eq!(json(levels), case.k("levels"), "{model:?}");
    }
    for case in fx.k("paths").as_array().expect("paths") {
        let env: HashMap<String, String> = from(&case.k("env"));
        let paths = autoreview_paths(case.k("agentDir").as_str().expect("dir"), &env, "/home/u");
        assert_eq!(json(paths), case.k("paths"), "{}", case.k("agentDir"));
    }
}

fn build(base: &Path, tree: &Value) {
    for entry in tree.as_array().expect("tree") {
        let path = base.join(entry.k("path").as_str().expect("path"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        if entry.k("dir") == Value::Bool(true) {
            std::fs::create_dir_all(&path).expect("mkdir");
        } else if let Some(target) = entry.k("link").as_str() {
            std::os::unix::fs::symlink(target, &path).expect("symlink");
        } else {
            std::fs::write(&path, entry.k("content").as_str().expect("content")).expect("write");
        }
    }
}

#[test]
fn review_prepare_discovers_dependencies_like_prepare_ts() {
    let fx = fixture("prepare.json");
    for case in fx.k("repos").as_array().expect("repos") {
        let repo = crate::common::tempdir().expect("tempdir");
        build(repo.path(), &case.k("tree"));
        assert_eq!(json(detect_ecosystems(repo.path())), case.k("detect"), "{}", case.k("tree"));
        assert_eq!(
            json(toolchain_requests(repo.path())),
            case.k("requests"),
            "{}",
            case.k("tree")
        );
        assert_eq!(
            json(environment_hash(repo.path(), None)),
            case.k("hash"),
            "{}",
            case.k("tree")
        );
        assert_eq!(
            json(environment_hash(repo.path(), Some("3.13"))),
            case.k("hashPython"),
            "{}",
            case.k("tree")
        );
    }
    let root = crate::common::tempdir().expect("tempdir");
    build(root.path(), &fx.k("miseTree"));
    let base = root.path().to_str().expect("utf-8 temp dir");
    for case in fx.k("mise").as_array().expect("mise") {
        let mut env = HashMap::new();
        if let Some(path) = case.k("path").as_str() {
            env.insert("PATH".to_string(), path.replace("<root>", base));
        }
        let setting: Option<Mise> = from(&case.k("setting"));
        let found =
            find_mise(&env, &format!("{base}/fakehome"), setting.as_ref()).map(|path| path.replace(base, "<root>"));
        assert_eq!(json(found), case.k("found"), "{case}");
    }
    let entries: Vec<ToolchainEntry> = crate::common::from_value(json!([
        { "tool": "python", "version": "3.12.9", "path": "/m/python/3.12.9", "source": "mise" },
        { "tool": "node", "version": "20.0", "path": "/m/node/20.0", "source": "mise", "installed": true },
        { "tool": "python", "version": "", "path": "/usr", "source": "system" },
        { "tool": "node", "version": "18", "path": "/u", "source": "uv", "installed": false },
    ]))
    .expect("entries");
    assert_eq!(json(describe_toolchain(&entries)), fx.k("describe"));
}

#[test]
fn review_plan_posts_like_plan_ts() {
    let fx = fixture("plan.json");
    for (number, case) in fx.k("plans").as_array().expect("plans").iter().enumerate() {
        let result: EngineResult = from(&case.k("result"));
        let options: PlanOptions = from(&case.k("options"));
        let verdict = decide_verdict_in(
            &result,
            options.self_authored,
            &options.state,
            options.block_at.as_deref(),
            None,
            options.max_pr_lines,
        );
        assert_eq!(json(&verdict), case.k("verdict"), "case {number}");
        assert_eq!(json(rank_findings(&result)), case.k("ranked"), "case {number}");
        let plan = plan_review(&result, &options);
        assert_eq!(json(&plan), case.k("plan"), "case {number}");
        assert_eq!(
            json(without_inline(&plan, &result)),
            case.k("withoutInline"),
            "case {number}"
        );
        let texts: Vec<String> = result.findings.iter().map(comment_text).collect();
        assert_eq!(json(texts), case.k("comments"), "case {number}");
    }
    let ranges = [(10, 20), (40, 45)];
    for place in fx.k("places").as_array().expect("places") {
        let line = place.i(0).as_i64().expect("line");
        assert_eq!(json(place_line(Some(&ranges), line)), place.i(1), "line {line}");
    }
    assert_eq!(place_line(Some(&[]), 3), None);
    assert_eq!(place_line(None, 3), None);
    assert_eq!(fx.k("emptyPlace"), Value::Null);
    for pair in fx.k("levels").as_array().expect("levels") {
        let finding = &pair.i(0);
        assert_eq!(
            level_of(finding.k("level").as_str(), finding.k("severity").as_str()),
            pair.i(1),
            "{finding}"
        );
    }
    let severities: Vec<&str> = LEVELS.iter().map(|level| severity_of(level)).collect();
    assert_eq!(json(severities), fx.k("severities"));
    assert_eq!(comment_marker("k-1"), fx.k("marker"));
    // An EngineFinding without optional fields deserializes (the old-scale engines' shape).
    let finding: EngineFinding =
        from(&json!({ "file": "a", "line": 1, "claim": "c", "verification": "confirmed" }));
    assert_eq!(finding.level(), "low");
}

#[test]
fn review_plan_incomplete_coverage_never_approves() {
    for result in [
        EngineResult::default(),
        EngineResult {
            complete: true,
            incomplete: vec!["2 reviewer passes failed".into()],
            ..EngineResult::default()
        },
    ] {
        let decision = decide_verdict(&result, None);
        assert_eq!(decision.verdict, Verdict::Comment, "{result:?}");
        assert_eq!(decision.reason, "coverage was incomplete");
    }
    let complete = EngineResult {
        complete: true,
        ..EngineResult::default()
    };
    assert_eq!(decide_verdict(&complete, None).verdict, Verdict::Approve);
}

#[test]
fn review_plan_comment_text_is_concise() {
    let finding = EngineFinding {
        level: Some("high".into()),
        claim: "total() skips the last item".into(),
        why: "range(len(items) - 1) stops one short".into(),
        level_reason: Some("every caller loses money".into()),
        source: Some("deep:structure".into()),
        ..EngineFinding::default()
    };
    assert_eq!(
        comment_text(&finding),
        "[high] total() skips the last item. range(len(items) - 1) stops one short."
    );
    let proven = EngineFinding {
        strength: Some("test".into()),
        ..finding
    };
    assert!(
        comment_text(&proven).ends_with(" Proven by a test run."),
        "{}",
        comment_text(&proven)
    );
}

fn sized(added: i64, removed: i64) -> EngineResult {
    EngineResult {
        complete: true,
        files: 7,
        added,
        removed,
        ..EngineResult::default()
    }
}

fn size_options(self_authored: bool, state: &str, max_pr_lines: Option<i64>) -> PlanOptions {
    PlanOptions {
        self_authored,
        state: state.into(),
        head_sha: "0".repeat(40),
        since_sha: None,
        signature: false,
        block_at: None,
        never_request_changes: false,
        max_comments: None,
        max_pr_lines,
        promotion: None,
        fresh_lines: None,
    }
}

#[test]
fn review_plan_blocks_pull_requests_over_the_size_limit() {
    let over = plan_review(&sized(2001, 1000), &size_options(false, "open", Some(3000)));
    assert_eq!(
        over.verdict,
        Verdict::RequestChanges,
        "3001 changed lines is over a 3000 line limit"
    );
    assert!(
        over.body
            .contains("3001 changed lines across 7 files, over the 3000 line limit; split this pull request."),
        "{}",
        over.body
    );
    let at = plan_review(&sized(2000, 1000), &size_options(false, "open", Some(3000)));
    assert_eq!(at.verdict, Verdict::Approve, "exactly the limit is allowed");
    let off = plan_review(&sized(9000, 1000), &size_options(false, "open", Some(0)));
    assert_eq!(off.verdict, Verdict::Approve, "a limit of 0 disables the guard");
    let unset = plan_review(&sized(9000, 1000), &size_options(false, "open", None));
    assert_eq!(unset.verdict, Verdict::Approve, "no limit given disables the guard");
    for (self_authored, state) in [(true, "open"), (false, "closed")] {
        let plan = plan_review(&sized(4000, 1000), &size_options(self_authored, state, Some(3000)));
        assert_eq!(
            plan.verdict,
            Verdict::Comment,
            "self_authored={self_authored} state={state}"
        );
    }
    let mut quiet = size_options(false, "open", Some(3000));
    quiet.never_request_changes = true;
    assert_eq!(plan_review(&sized(4000, 1000), &quiet).verdict, Verdict::Comment);
}

#[test]
fn review_prepare_discovers_nested_node_manifests_and_uv_lock() {
    let repo = crate::common::tempdir().expect("tempdir");
    build(
        repo.path(),
        &json!([
            { "path": "backend/package.json", "content": "{\"name\":\"backend\"}" },
            { "path": "backend/package-lock.json", "content": "{\"lockfileVersion\":3}" },
            { "path": "frontend/package.json", "content": "{\"name\":\"frontend\"}" },
            { "path": "frontend/pnpm-lock.yaml", "content": "lockfileVersion: 9\n" },
            { "path": "ml/pyproject.toml", "content": "[project]\nname = \"ml\"\n" },
            { "path": "ml/uv.lock", "content": "version = 1\n" },
            { "path": "node_modules/pkg/package.json", "content": "{}" },
            { "path": "frontend/dist/package-lock.json", "content": "{}" },
            { "path": ".hidden/package.json", "content": "{}" },
            { "path": "a/b/c/d/e/package.json", "content": "{}" }
        ]),
    );
    let found = detect_ecosystems(repo.path());
    assert_eq!(found.python, vec!["ml/pyproject.toml", "ml/uv.lock"]);
    assert_eq!(
        found.node,
        vec![
            "backend/package-lock.json",
            "backend/package.json",
            "frontend/package.json",
            "frontend/pnpm-lock.yaml",
        ]
    );
    let hash_before = environment_hash(repo.path(), None);
    std::fs::write(repo.path().join("backend/package-lock.json"), "{\"lockfileVersion\":4}").expect("write");
    assert_ne!(environment_hash(repo.path(), None), hash_before);
    let hash_after_node = environment_hash(repo.path(), None);
    std::fs::write(repo.path().join("ml/uv.lock"), "version = 2\n").expect("write");
    assert_ne!(environment_hash(repo.path(), None), hash_after_node);
}
