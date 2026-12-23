//! Playbook routing tests (session_core::playbook_route).

use serde_json::json;
use session_core::playbook_route::{MAX_PLAYBOOK_CHARS, playbook_message, route, shown};
use std::path::Path;

#[test]
fn playbook_route_picks_the_first_matching_route() {
    assert_eq!(
        route("the login test fails after the upgrade, please fix it").map(|r| r.0),
        Some("bug-fix")
    );
    assert_eq!(
        route("Rename formatMessageTime to formatTimestamp and update every caller").map(|r| r.0),
        Some("refactoring")
    );
    assert_eq!(
        route("add a --json flag to the usage command").map(|r| r.0),
        Some("feature")
    );
    assert_eq!(
        route("how does the session worker start up").map(|r| r.0),
        Some("investigation")
    );
    assert_eq!(
        route("the dashboard got slow since last week").map(|r| r.0),
        Some("perf-issue")
    );
    assert_eq!(route("ok thanks"), None, "short replies");
    assert_eq!(route("do it all"), None, "casual short replies");
    assert_eq!(route("looks good"), None, "casual acknowledgments");
    assert_eq!(route("fix the build").map(|r| r.0), Some("bug-fix"));
    assert_eq!(route("refactor this module").map(|r| r.0), Some("refactoring"));
    assert_eq!(route("open a pr").map(|r| r.0), Some("opening-a-pr"));
    assert_eq!(route("babysit this pr").map(|r| r.0), Some("babysit"));
    assert_eq!(route("ship the stack").map(|r| r.0), Some("shipping"));
    assert_eq!(route("prune stale worktrees").map(|r| r.0), Some("worktree-cleanup"));
    assert_eq!(route("run an eval on this skill").map(|r| r.0), Some("eval"));
    assert_eq!(
        route("debug the memory leak in worker").map(|r| r.0),
        Some("runtime-forensics")
    );
    assert_eq!(route("/model claude opus five now please"), None, "commands");
    assert_eq!(route("summarize what we did in this session today"), None, "no route");
}

#[test]
fn playbook_route_reads_a_question_as_an_investigation() {
    let name = |text: &str| route(text).map(|r| r.0);
    for text in [
        "check why the nightly job stopped running",
        "compare our reviews with the other reviewers",
        "measure how often memory recalls something useful",
        "what can we take from this repository",
        "whats your plan to fix?",
        "so the import will fail if no session is open?",
        "what is wrong with the parser output",
        "look at the recent commits to see what is already fixed",
    ] {
        assert_eq!(name(text), Some("investigation"), "{text}");
    }
    assert_eq!(
        name("why are we slower than the other reviewer?"),
        Some("perf-issue"),
        "a question still opens a playbook that fits it better"
    );
    for text in [
        "check why the build fails and fix it",
        "how do I fix the failing login test",
        "lets fix the flaky upload test?",
    ] {
        assert_eq!(name(text), Some("bug-fix"), "{text}");
    }
    assert_eq!(name("lets add a --json flag to usage?"), Some("feature"));
}

#[test]
fn playbook_route_tells_a_request_from_a_status_question_or_a_document() {
    let name = |text: &str| route(text).map(|r| r.0);
    assert_eq!(
        name("did you fix the tests and the other finding"),
        Some("investigation")
    );
    assert_eq!(
        name("fix the contradictions but leave it to the model, would this work?"),
        Some("bug-fix")
    );
    assert_eq!(
        name("I want the observer to tell the main agent its findings"),
        Some("feature")
    );
    assert_eq!(name("lets integrate memory into self review?"), Some("feature"));
    assert_eq!(name("create a decision matrix for the three options"), None);
    assert_eq!(name("do what you think is best here"), None);
}

#[test]
fn playbook_route_reads_only_the_ends_of_a_long_message() {
    let name = |text: &str| route(text).map(|r| r.0);
    let menu = "Product Pricing Docs Blog Careers Contact ".repeat(8);
    let pasted = "the build fails with a crash in the parser ".repeat(20);
    let footer = "Terms Privacy Status Security All rights reserved ".repeat(8);
    assert_eq!(name(&format!("{menu}{pasted}{footer}")), None, "a pasted page");
    assert_eq!(
        name(&format!("{menu}{pasted}{footer}are we doing something similar here?")),
        Some("investigation"),
        "the question after the paste"
    );
    assert_eq!(
        name(&format!("{menu}{pasted}{footer}fix this when I switch models")),
        Some("bug-fix"),
        "the request after the paste"
    );
    assert_eq!(
        name(&format!("the upload test fails, the log is below {footer}{footer}")),
        Some("bug-fix"),
        "the request before the paste"
    );
}

#[test]
fn playbook_route_opens_once_with_the_playbook_text() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("playbooks")).unwrap();
    std::fs::write(
        dir.path().join("playbooks/refactoring.md"),
        "### Refactoring\n\n1. Pin the contract.\n",
    )
    .unwrap();
    let text = "Rename formatMessageTime to formatTimestamp in lib/date-utils.ts";
    let message = playbook_message(text, dir.path(), &[], 7).unwrap();
    let content = message["content"].as_str().unwrap();
    assert!(
        content.starts_with("[playbook] This request reads as a Refactoring."),
        "{content}"
    );
    assert!(
        content.ends_with("### Refactoring\n\n1. Pin the contract."),
        "{content}"
    );
    assert!(
        content.contains("spec_api.write("),
        "work that changes code starts from a spec: {content}"
    );
    std::fs::write(dir.path().join("playbooks/investigation.md"), "### Investigation\n").unwrap();
    let reading = playbook_message("how does the session worker start up", dir.path(), &[], 7).unwrap();
    assert!(
        !reading["content"].as_str().unwrap().contains("spec_api"),
        "reading changes nothing: {reading}"
    );
    let entries = [json!({"type": "message", "message": message})];
    assert_eq!(shown(&entries), ["refactoring"]);
    assert_eq!(playbook_message(text, dir.path(), &shown(&entries), 8), None, "once");
    let compacted = [entries[0].clone(), json!({"type": "compaction"})];
    assert!(
        playbook_message(text, dir.path(), &shown(&compacted), 9).is_some(),
        "again after a compaction"
    );
    assert_eq!(
        playbook_message("fix the crash in the parser module now", dir.path(), &[], 7),
        None,
        "missing file"
    );
}

#[test]
fn playbook_route_covers_specialized_playbooks() {
    let name = |text: &str| route(text).map(|r| r.0);
    assert_eq!(name("fuzz the JSON parser for panics"), Some("fuzzing"));
    assert_eq!(name("hillclimb this benchmark until p99 drops"), Some("hillclimb"));
    assert_eq!(
        name("make the header pixel-exact with the figma mockup"),
        Some("visual-parity")
    );
    assert_eq!(
        name("resume the prior session from where it stopped"),
        Some("session-pickup")
    );
    assert_eq!(name("pause safely so another run can continue"), Some("pause-safely"));
    assert_eq!(
        name("going to bed, run until done and all tests pass"),
        Some("autonomous-run")
    );
    assert_eq!(
        name("orchestrate this queue of PRs across the repo"),
        Some("orchestrate")
    );
}

fn rigor_fixture_with_skill(skill_md: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("playbooks")).unwrap();
    std::fs::write(dir.path().join("SKILL.md"), skill_md).unwrap();
    std::fs::write(dir.path().join("playbooks/bug-fix.md"), "### Bug fix\n1. Repro.\n").unwrap();
    std::fs::write(
        dir.path().join("playbooks/refactoring.md"),
        "### Refactoring\n1. Pin.\n",
    )
    .unwrap();
    dir
}

fn rigor_fixture() -> tempfile::TempDir {
    rigor_fixture_with_skill(concat!(
        "---\nname: rigor\n---\n\n# Rigor\n\n",
        "## Non-negotiables\n\n- Keep diffs small.\n\n",
        "## Principles\n\n- Prove It Works.\n\n",
        "## Playbooks\n\n- Bug fix.\n",
    ))
}

#[test]
fn playbook_route_attaches_rigor_core_only_on_first_playbook() {
    let dir = rigor_fixture();

    let first = playbook_message("fix the crash in parser", dir.path(), &[], 1).unwrap();
    let first_text = first["content"].as_str().unwrap();
    assert!(first_text.contains("## Non-negotiables"), "{first_text}");
    assert!(first_text.contains("## Principles"), "{first_text}");
    assert!(!first_text.contains("## Playbooks"), "{first_text}");

    let second = playbook_message(
        "refactor the parser module cleanly",
        dir.path(),
        &["bug-fix".to_string()],
        2,
    )
    .unwrap();
    let second_text = second["content"].as_str().unwrap();
    assert!(!second_text.contains("## Non-negotiables"), "{second_text}");
}

#[test]
fn playbook_route_every_bundled_playbook_fits_within_max_playbook_chars() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/skills/pstack/rigor/playbooks");
    let mut checked = 0usize;
    for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let chars = text.trim().chars().count();
        assert!(
            chars <= MAX_PLAYBOOK_CHARS,
            "bundled playbook {} is {chars} chars, exceeding MAX_PLAYBOOK_CHARS ({MAX_PLAYBOOK_CHARS})",
            path.display()
        );
        checked += 1;
    }
    assert!(checked > 0, "expected bundled playbooks in {}", dir.display());
}

#[test]
fn playbook_route_narrows_fix_questions_to_explicit_how_to_fix() {
    let name = |text: &str| route(text).map(|r| r.0);
    for text in [
        "okay so whats the other bug we caaan fix",
        "whats your plan to fix",
        "what else can we repair here",
    ] {
        assert_eq!(
            name(text),
            Some("investigation"),
            "general question mentioning fix/repair must route to investigation: {text}"
        );
    }
    for text in [
        "how do I fix the failing login test",
        "how should we solve this crash",
        "how can we repair the broken index",
    ] {
        assert_eq!(
            name(text),
            Some("bug-fix"),
            "explicit how-to-fix question must route to bug-fix: {text}"
        );
    }
}

#[test]
fn playbook_route_matches_cleanup_and_speed_up_without_casual_false_positives() {
    let name = |text: &str| route(text).map(|r| r.0);
    for text in [
        "lets do our playbook in improving this codebase poteto mode cut all prose docs specs that drift",
        "remove all comments from this module",
        "remove all comments",
        "strip dead code in the parser",
        "strip dead code",
        "simplify the session loader logic",
        "run no-prose on this repo",
        "deduplicate the helper functions",
    ] {
        assert_eq!(
            name(text),
            Some("refactoring"),
            "cleanup/refactoring prompt must route to refactoring: {text}"
        );
    }
    for text in ["speed up the tsconfig build", "speed up tsconfig"] {
        assert_eq!(
            name(text),
            Some("perf-issue"),
            "speed-up prompt must route to perf-issue: {text}"
        );
    }
    for text in [
        "remove all of those",
        "ok thanks",
        "do it all",
        "looks good",
        "improve it",
    ] {
        assert_eq!(
            name(text),
            None,
            "casual short reply without a route target must return None: {text}"
        );
    }
}

#[test]
fn playbook_route_reminds_principles_and_reply_items_on_every_routed_playbook() {
    let dir = rigor_fixture();

    let first = playbook_message("fix the crash in parser", dir.path(), &[], 1).unwrap();
    let first_text = first["content"].as_str().unwrap();
    let first_head = first_text.split("\n\n### Bug fix").next().unwrap();
    assert!(
        first_head.contains("principles that shaped decisions") && first_head.contains("Reply items"),
        "first routed playbook head must remind principles and Reply items: {first_head}"
    );
    assert!(first_text.contains("## Non-negotiables"), "{first_text}");

    let second = playbook_message(
        "refactor the parser module cleanly",
        dir.path(),
        &["bug-fix".to_string()],
        2,
    )
    .unwrap();
    let second_text = second["content"].as_str().unwrap();
    let second_head = second_text.split("\n\n### Refactoring").next().unwrap();
    assert!(
        second_head.contains("principles that shaped decisions") && second_head.contains("Reply items"),
        "second routed playbook head must also remind principles and Reply items: {second_head}"
    );
    assert!(!second_text.contains("## Non-negotiables"), "{second_text}");
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn check_fuzz_prompt(seed: u64, words: &[&str], opener: &str, rigor_dir: &Path) {
    const CHANGES_CODE: &[&str] = &[
        "babysit",
        "shipping",
        "opening-a-pr",
        "worktree-cleanup",
        "authoring-a-skill",
        "fuzzing",
        "hillclimb",
        "visual-parity",
        "autonomous-run",
        "orchestrate",
        "prototype",
        "multi-phase-plan",
        "bug-fix",
        "refactoring",
        "feature",
    ];

    let prompt = words.join(" ");
    let routed = route(&prompt);
    if words.len() < 2 {
        assert_eq!(routed, None, "seed={seed} prompt={prompt:?}");
    }
    assert_eq!(
        route(&format!("  /{prompt}")),
        None,
        "slash command must return None: seed={seed} prompt={prompt:?}"
    );
    if !words.is_empty() {
        let question = format!("{opener} {prompt}?");
        if let Some((stem, _)) = route(&question) {
            assert!(
                !CHANGES_CODE.contains(&stem),
                "question routed to CHANGES_CODE ({stem}): seed={seed} question={question:?}"
            );
        }
    }
    if let Some((stem, _)) = routed {
        assert_eq!(
            playbook_message(&prompt, rigor_dir, &[stem.to_string()], seed),
            None,
            "re-emitted shown playbook {stem}: seed={seed} prompt={prompt:?}"
        );
    }
}

#[test]
fn playbook_route_property_fuzz_invariants() {
    const QUESTION_OPENERS: &[&str] = &[
        "what", "whats", "why", "where", "when", "who", "which", "is", "are", "was", "were", "does", "did",
    ];
    const TOKENS: &[&str] = &[
        "fix",
        "bug",
        "crash",
        "refactor",
        "rename",
        "simplify",
        "dedup",
        "poteto",
        "prose",
        "comments",
        "dead",
        "code",
        "remove",
        "strip",
        "cut",
        "speed",
        "up",
        "slow",
        "add",
        "implement",
        "build",
        "feature",
        "babysit",
        "pr",
        "ship",
        "stack",
        "fuzz",
        "eval",
        "skill",
        "worktree",
        "leak",
        "flamegraph",
        "prototype",
        "plan",
        "module",
        "parser",
        "tsconfig",
        "session",
        "the",
        "all",
        "of",
        "those",
        "this",
        "repo",
        "codebase",
        "how",
        "do",
        "we",
        "repair",
        "solve",
        "improve",
        "it",
        "looks",
        "good",
        "日本語",
        "🚀",
        "—",
        "café",
        "naïve",
    ];

    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("playbooks")).unwrap();
    for (stem, _, _) in session_core::playbook_route::ROUTES {
        std::fs::write(
            dir.path().join("playbooks").join(format!("{stem}.md")),
            format!("### {stem}\n1. Step.\n"),
        )
        .unwrap();
    }

    let mut total_inputs = 0usize;
    for seed in 1u64..=64 {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).max(1);
        for case_idx in 0..200 {
            total_inputs += 1;
            let len = match case_idx % 8 {
                0 => 0,
                1 => 1,
                2 => 90 + (xorshift64(&mut rng) as usize % 30),
                _ => 2 + (xorshift64(&mut rng) as usize % 12),
            };
            let words: Vec<&str> = (0..len)
                .map(|_| TOKENS[xorshift64(&mut rng) as usize % TOKENS.len()])
                .collect();
            let opener = QUESTION_OPENERS[xorshift64(&mut rng) as usize % QUESTION_OPENERS.len()];
            check_fuzz_prompt(seed, &words, opener, dir.path());
        }
    }
    assert!(total_inputs >= 10_000, "expected >=10k fuzz inputs, got {total_inputs}");
}
#[test]
fn playbook_route_attaches_tier_routing_and_falls_back_to_non_negotiables() {
    let full = rigor_fixture_with_skill(concat!(
        "---\nname: rigor\n---\n\n# Rigor\n\n",
        "## Automatic Tier Routing (size the ceremony to the diff)\n\n- Tier S / M / L.\n\n",
        "## Non-negotiables\n\n- Keep diffs small.\n\n",
        "## Principles\n\n- Prove It Works.\n\n",
        "## Playbooks\n\n- Bug fix.\n",
    ));

    let first = playbook_message("fix the crash in parser", full.path(), &[], 1).unwrap();
    let first_text = first["content"].as_str().unwrap();
    assert!(
        first_text.contains("## Automatic Tier Routing"),
        "first routed playbook must include Automatic Tier Routing: {first_text}"
    );
    assert!(
        first_text.contains("## Non-negotiables"),
        "first routed playbook must include Non-negotiables: {first_text}"
    );
    assert!(
        !first_text.contains("## Playbooks"),
        "rigor_core must stop before Playbooks: {first_text}"
    );

    let second = playbook_message(
        "refactor the parser module cleanly",
        full.path(),
        &["bug-fix".to_string()],
        2,
    )
    .unwrap();
    let second_text = second["content"].as_str().unwrap();
    assert!(
        !second_text.contains("## Automatic Tier Routing"),
        "second routed playbook must not repeat Automatic Tier Routing: {second_text}"
    );
    assert!(
        !second_text.contains("## Non-negotiables"),
        "second routed playbook must not repeat Non-negotiables: {second_text}"
    );

    let fallback = rigor_fixture();
    let fb_first = playbook_message("fix the crash in parser", fallback.path(), &[], 3).unwrap();
    let fb_text = fb_first["content"].as_str().unwrap();
    assert!(
        fb_text.contains("## Non-negotiables"),
        "fallback fixture without Automatic Tier Routing must still attach Non-negotiables: {fb_text}"
    );
    assert!(
        !fb_text.contains("## Playbooks"),
        "fallback fixture must stop before Playbooks: {fb_text}"
    );
}

#[test]
fn bundled_rigor_and_core_playbooks_wire_all_verification_gates() {
    let rigor_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/coding-agent/skills/pstack/rigor");
    let targets = [
        ("SKILL.md", rigor_dir.join("SKILL.md"), false),
        ("feature.md", rigor_dir.join("playbooks/feature.md"), true),
        ("bug-fix.md", rigor_dir.join("playbooks/bug-fix.md"), true),
        ("refactoring.md", rigor_dir.join("playbooks/refactoring.md"), true),
        ("opening-a-pr.md", rigor_dir.join("playbooks/opening-a-pr.md"), true),
        ("fuzzing.md", rigor_dir.join("playbooks/fuzzing.md"), true),
    ];

    for (label, path, is_playbook) in targets {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let lower = text.to_ascii_lowercase();
        assert!(
            lower.contains("stitch"),
            "{label} must wire STITCH++ fuzzing (`stitch`)"
        );
        assert!(
            lower.contains("ultron verify pbt") && lower.contains("tear"),
            "{label} must wire Tear PBT/MBT (`ultron verify pbt` and `tear`)"
        );
        assert!(
            lower.contains("ultron verify ui-fuzz") && lower.contains("bombadil"),
            "{label} must wire Bombadil UI fuzzing (`ultron verify ui-fuzz` and `bombadil`)"
        );
        if matches!(label, "SKILL.md" | "feature.md" | "opening-a-pr.md") {
            assert!(
                lower.contains("tla-ts") && lower.contains("tla-py") && lower.contains("lynx"),
                "{label} must wire TLA-ts (TS), tla-py (Python) and Lynx/Lean 4 (Elixir/Phoenix)"
            );
        }
        if label == "fuzzing.md" {
            assert!(
                text.contains("Opening a PR") && text.contains("bombadilStatus") && lower.contains("verifier receipt"),
                "fuzzing.md must reference Opening a PR, bombadilStatus, and verifier receipt"
            );
        } else {
            assert!(
                text.contains("verifier-receipt.json") || text.contains("verify_swarm"),
                "{label} must wire independent verifier receipt (`verifier-receipt.json` or `verify_swarm`)"
            );
        }
        if is_playbook {
            let chars = text.trim().chars().count();
            assert!(
                chars <= MAX_PLAYBOOK_CHARS,
                "{label} is {chars} chars, exceeding MAX_PLAYBOOK_CHARS ({MAX_PLAYBOOK_CHARS})"
            );
        }
    }
}
