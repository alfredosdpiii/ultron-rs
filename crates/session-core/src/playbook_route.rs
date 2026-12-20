//! Playbook routing (Rust-only, engineering mode): a user message that asks for engineering work opens its run with
//! the rigor playbook that fits it, whole, before the first edit.
//!
//! Problem: the prompt and the situational skills name rigor and its playbooks, and a model did not read them: not
//! from the prompt, not from a pointer, not from the playbook list given after its edits. What arrived before the
//! action it governs (the refused commit) changed what the model did; what arrived after it did not.
//!
//! Fix: the request is matched against keyword routes ([`ROUTES`], first match wins) and the run opens with an
//! `ultron.playbook` message holding that playbook's steps. A playbook already shown since the last compaction is not
//! shown again.
//!
//! Two rules keep the keywords to the request itself. A question is not a request to change code ("whats your plan
//! to fix?"), so it opens no playbook that changes code and falls to Investigation. And a long message is mostly
//! pasted material (a web page, a traceback, a report) whose words are not the user's, so only its first and last
//! [`EDGE_WORDS`] words are read: the request stands before or after the paste.

use crate::json_ext::JsonExt;
use ultron_regex::Regex;
use ultron_json::{JsonValue as Value};
use std::path::Path;
use std::sync::LazyLock;

pub const PLAYBOOK_CUSTOM_TYPE: &str = "ultron.playbook";
/// A playbook longer than this is named, not added whole.
pub const MAX_PLAYBOOK_CHARS: usize = 8000;

/// (playbook file stem, title, request pattern), in priority order.
// ponytail: keyword routes, not a model call; a wrong pick costs one read of the right playbook. Ask a small
pub const ROUTES: &[(&str, &str, &str)] = &[
    (
        "babysit",
        "Babysit",
        r"(?i)\b(babysit|get (this|the) pr green|fix ci|address review comments?|resolve review threads?)\b",
    ),
    ("shipping", "Shipping", r"(?i)\b(land|merge|ship) (the|this) stack\b"),
    (
        "opening-a-pr",
        "Opening a PR",
        r"(?i)\b((open|create|submit|file) (a |the )?(pr|pull request)|gh pr create)\b",
    ),
    (
        "worktree-cleanup",
        "Worktree cleanup",
        r"(?i)\b((clean ?up|prune|remove) (old |stale |merged )?worktrees?)\b",
    ),
    (
        "authoring-a-skill",
        "Authoring a skill",
        r"(?i)\b((write|create|edit|author|update) (a |the )?(new )?(skill|SKILL\.md))\b",
    ),
    (
        "eval",
        "Eval",
        r"(?i)\b(run an? eval|eval(uate)? (this|the) (skill|prompt|change))\b",
    ),
    (
        "fuzzing",
        "Fuzzing",
        r"(?i)\b(fuzz(ing|er)?|stitch[- ]fuzz|property[- ]based fuzz|coverage[- ]guided)\b",
    ),
    (
        "hillclimb",
        "Hillclimb",
        concat!(
            r"(?i)\b(hill ?climb(ing)?|iteratively (improve|optimize) (this|the) ",
            r"(metric|score|benchmark)|keep iterating (on|until) (the )?(metric|score|target))\b",
        ),
    ),
    (
        "visual-parity",
        "Visual parity",
        concat!(
            r"(?i)\b(visual parity|pixel[- ]exact|pixel[- ]perfect|",
            r"match (the )?(figma|mockup|screenshot|design) (pixel|exactly))\b",
        ),
    ),
    (
        "session-pickup",
        "Session pickup",
        concat!(
            r"(?i)\b((pick ?up|resume|take over|continue) (from )?(the |a )?",
            r"(prior|previous|last|earlier|in-?flight) (session|agent|run|work)|session pickup)\b",
        ),
    ),
    (
        "pause-safely",
        "Pause safely",
        concat!(
            r"(?i)\b(pause safely|hand ?off (this|the) (session|work|run)|",
            r"checkpoint (and|before) (pause|stop|stopping)|prepare (for )?(a )?cold start)\b",
        ),
    ),
    (
        "autonomous-run",
        "Autonomous run",
        concat!(
            r"(?i)\b(autonomous run|run (until|til) (done|green|passing)|",
            r"don'?t stop until|going to bed|overnight run)\b",
        ),
    ),
    (
        "orchestrate",
        "Orchestrate",
        concat!(
            r"(?i)\b(orchestrate|multi-?day program|queue of (many )?prs?|",
            r"run (the|this) (pr )?queue|autopilot (full|stack))\b",
        ),
    ),
    (
        "runtime-forensics",
        "Runtime forensics",
        r"(?i)\b(memory leak|idle spin|cpu spike|deadlock|hang(s|ing)? indefinitely)\b",
    ),
    (
        "trace-forensics",
        "Trace forensics",
        r"(?i)\b(flamegraph|heap snapshot|cpu profile|perf trace)\b",
    ),
    (
        "prototype",
        "Prototype",
        r"(?i)\b(prototype|quick spike|throwaway sketch)\b",
    ),
    (
        "multi-phase-plan",
        "Multi-phase plan",
        r"(?i)\b(multi-?phase plan|stacked prs?|migration plan)\b",
    ),
    (
        "bug-fix",
        "Bug fix",
        r"(?i)\b(fix(es)?|bug|broken|crash(es|ing)?|regression|fails?|failing|doesn'?t work|not working|wrong)\b",
    ),
    (
        "perf-issue",
        "Perf issue",
        r"(?i)\b(slow(er|ness)?|perf(ormance)?|latency|speed (it )?up|faster)\b",
    ),
    (
        "refactoring",
        "Refactoring",
        concat!(
            r"(?i)\b(refactor\w*|rename\w*|extract|inline|restructure|reorgani[sz]e|",
            r"clean ?up|split (up )?|move \w+ (to|into)|simplif(y|ying)|dedup(licat(e|ing))?|",
            r"poteto|no-?(prose|comments)|",
            r"(remove|strip|cut|delete|drop) (all |unused |stale |dead |needless )?",
            r"(comments?|dead code|prose|drift(ing)? (docs?|specs?)|bloat)|",
            r"improv(e|ing) (this|the) (codebase|repo|code))\b",
        ),
    ),
    (
        "feature",
        "Feature",
        r"(?i)\b(add|implement|build|support|introduce|create|make it|integrate|new (option|flag|command|endpoint|page)|i (want|need) (a|an|it to|ultron to|this to|the \w+ to))\b",
    ),
    (
        "investigation",
        "Investigation",
        r"(?i)\b(how (does|do|is)|why (does|do|is)|investigate|explain|are we sure|check|compare|measure|audit|analy[sz]e|look (at|into)|find out|what (can|else|do|does|is|are)|want to (know|understand))\b",
    ),
];

/// Words read at each end of a message longer than both ends together.
pub const EDGE_WORDS: usize = 40;
/// The playbooks that change code: a question opens none of them.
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
/// Playbooks that do not open a new branch spec before the first edit.
const NO_SPEC: &[&str] = &[
    "investigation",
    "runtime-forensics",
    "trace-forensics",
    "eval",
    "worktree-cleanup",
    "babysit",
    "shipping",
    "opening-a-pr",
    "session-pickup",
    "pause-safely",
    "orchestrate",
];
const INVESTIGATION: (&str, &str) = ("investigation", "Investigation");

static OPENS_AS_QUESTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(so |i see,? |and |but |also |ok(ay)?,? )*(what'?s?|why|how|is|are|was|were|does|did|which|where|who|when|do (we|you|i|they))\b",
    )
    .expect("valid pattern")
});
/// "lets add a flag?" and "fix the parser, and what broke it?" ask for the change.
static OPENS_AS_REQUEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(ok(ay)?,? |so |and |also |yes,? )*",
        r"(lets|let's|please|fix|add|implement|build|make|create|rename|refactor|",
        r"clean ?up|prune|remove|strip|cut|simplify|dedup(licate)?|speed (it )?up|",
        r"babysit|open|ship|land|prototype|eval(uate)?|fuzz|hill ?climb|",
        r"resume|pause|orchestrate|investigate|debug|trace|",
        r"i (want|need) (a|an|it to|ultron to|this to|the \w+ to))\b",
    ))
    .expect("valid pattern")
});
/// "did you fix the tests" asks what happened, not for the fix.
static ASKS_FOR_STATUS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(so |i see,? |and |but |also |ok(ay)?,? )*(did|is|are|was|were|has|have)\b")
        .expect("valid pattern")
});
/// A document to write is not a feature to build.
static ASKS_FOR_A_DOCUMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(write-?up|slides?|decision matrix|presentation|pdf|diagram)\b").expect("valid pattern")
});
/// "how do I fix the failing test" asks for the fix.
static ASKS_FOR_A_FIX: LazyLock<Regex> =
    LazyLock::new(
        || match Regex::new(r"(?i)\bhow (do|can|should) (i|we) (fix|repair|solve)\b") {
            Ok(re) => re,
            Err(err) => panic!("valid pattern: {err}"),
        },
    );

static COMPILED: LazyLock<Vec<(&'static str, &'static str, Regex)>> = LazyLock::new(|| {
    ROUTES
        .iter()
        .map(|(file, title, pattern)| (*file, *title, Regex::new(pattern).expect("valid route")))
        .collect()
});

/// The playbook (file stem, title) for a user message, `None` for a command, a short reply or no match.
pub fn route(text: &str) -> Option<(&'static str, &'static str)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if text.trim_start().starts_with('/') || words.len() < 2 {
        return None;
    }
    let read = edge_window(&words);
    let is_request = OPENS_AS_REQUEST.is_match(&read);
    if words.len() < 5 && !is_request {
        return None;
    }
    let question = !is_request && reads_as_question(&read);
    let document = ASKS_FOR_A_DOCUMENT.is_match(&read);
    COMPILED
        .iter()
        .find(|(file, _, pattern)| route_allowed(file, question, document) && pattern.is_match(&read))
        .map(|(file, title, _)| (*file, *title))
        .or(question.then_some(INVESTIGATION))
}

fn edge_window(words: &[&str]) -> String {
    if words.len() > 2 * EDGE_WORDS {
        [&words[..EDGE_WORDS], &words[words.len() - EDGE_WORDS..]]
            .concat()
            .join(" ")
    } else {
        words.join(" ")
    }
}

fn reads_as_question(read: &str) -> bool {
    read.ends_with('?')
        || ASKS_FOR_STATUS.is_match(read)
        || (OPENS_AS_QUESTION.is_match(read) && !ASKS_FOR_A_FIX.is_match(read))
}

fn route_allowed(file: &str, question: bool, document: bool) -> bool {
    !(question && CHANGES_CODE.contains(&file)) && !(document && file == "feature")
}

/// Playbooks shown on the branch since its last compaction.
pub fn shown(entries: &[Value]) -> Vec<String> {
    session_journal::context::custom_details_since_compaction(entries, PLAYBOOK_CUSTOM_TYPE)
        .into_iter()
        .filter_map(|details| details.at("playbook").as_str().map(str::to_string))
        .collect()
}

fn rigor_core(rigor_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(rigor_dir.join("SKILL.md")).ok()?;
    let start = raw
        .find("## Automatic Tier Routing")
        .or_else(|| raw.find("## Non-negotiables"))?;
    let tail = &raw[start..];
    let body = match tail.find("\n## Playbooks") {
        Some(end) => &tail[..end],
        None => tail,
    };
    let trimmed = body.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// The message that opens a run of `text`: the fitting playbook from `rigor_dir` (the rigor skill's directory),
/// unless `shown` has it or its file is missing.
pub fn playbook_message(text: &str, rigor_dir: &Path, shown: &[String], timestamp: u64) -> Option<Value> {
    let (file, title) = route(text)?;
    if shown.iter().any(|name| name == file) {
        return None;
    }
    let path = rigor_dir.join("playbooks").join(format!("{file}.md"));
    let body = std::fs::read_to_string(&path).ok()?;
    let body = body.trim();
    let dir = rigor_dir.display();
    let spec = if NO_SPEC.contains(&file) {
        ""
    } else {
        concat!(
            " Before the first edit, also write what the finished work must do: ",
            "`import spec_api; print(spec_api.write(title, goal, [one sentence per ",
            "behaviour a check can show true or false]))`; `help(spec_api)` has the rest. ",
            "You are the owner and long-term maintainer of this codebase, and its design ",
            "is up to you."
        )
    };
    let head = format!(
        concat!(
            "[playbook] This request reads as a {title}. Follow rigor's {title} ",
            "playbook below: put its steps in state[\"plan\"] before your first edit ",
            "and work through them; a step you skip stays with `skip: <reason>`. ",
            "Name a better-fitting playbook in one line if this one is wrong. ",
            "Close every completed reply with the principles that shaped decisions ",
            "(only leaves read this session) and the playbook's Reply items. ",
            "Paths are relative to {dir}.{spec}"
        ),
        title = title,
        dir = dir,
        spec = spec,
    );
    let mut content = if body.chars().count() > MAX_PLAYBOOK_CHARS {
        format!("{head}\nRead {} now, before the first edit.", path.display())
    } else {
        format!("{head}\n\n{body}")
    };
    if shown.is_empty()
        && let Some(core) = rigor_core(rigor_dir)
    {
        content.push_str("\n\n");
        content.push_str(&core);
    }
    Some(json!({
        "role": "custom",
        "customType": PLAYBOOK_CUSTOM_TYPE,
        "content": content,
        "display": true,
        "details": {"playbook": file},
        "timestamp": timestamp,
    }))
}
