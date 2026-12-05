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

#[test]
fn playbook_route_attaches_rigor_core_only_on_first_playbook() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("playbooks")).unwrap();
    std::fs::write(
        dir.path().join("SKILL.md"),
        concat!(
            "---\nname: rigor\n---\n\n# Rigor\n\n",
            "## Non-negotiables\n\n- Keep diffs small.\n\n",
            "## Principles\n\n- Prove It Works.\n\n",
            "## Playbooks\n\n- Bug fix.\n",
        ),
    )
    .unwrap();
    std::fs::write(dir.path().join("playbooks/bug-fix.md"), "### Bug fix\n1. Repro.\n").unwrap();
    std::fs::write(
        dir.path().join("playbooks/refactoring.md"),
        "### Refactoring\n1. Pin.\n",
    )
    .unwrap();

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
