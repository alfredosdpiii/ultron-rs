//! Test-only transformations of the recorded TypeScript expectations into what the Rust pipeline sends and prints.

use serde_json::{Value, json};

/// Where `ultron autoreview --help` differs from the recorded TypeScript text (recorded, Rust): the ban commands,
/// `autoreview.ban`, `eval` and `register` are Rust only.
pub(super) const USAGE_EDITS: [(&str, &str); 7] = [
    (
        "  status                       Accounts, last poll, queue and recent reviews\n",
        concat!(
            "  status                       Accounts, bans (when any), last poll, queue and ",
            "recent reviews\n",
            "  ban <login> [--account <login | host/login | *>]\n",
            "                               Never review <login>'s pull requests, nor act on ",
            "their review requests and mentions;\n",
            "                               for every logged-in account (*) unless --account ",
            "limits it to one\n",
            "  unban <login> [--account <login | host/login | *>]\n",
            "                               Lift that ban (default: the one for every account, ",
            "*)\n",
            "  bans                         The bans (autoreview.ban), by account\n",
        ),
    ),
    (
        concat!(
            "  --json                       Machine-readable output (review, once, status)\n",
            "  --account <login>            review: the account to review as (default: the first ",
            "logged-in account of the host)\n",
        ),
        concat!(
            "  --json                       Machine-readable output (review, once, status, bans, ",
            "eval, register)\n",
            "  --account <login>            review: the account to review as (default: the first ",
            "logged-in account of the host);\n",
            "                               ban, unban: the reviewing account the ban is for ",
            "(default: every account, *)\n",
        ),
    ),
    ("learn, skipBots.\n", "learn, skipBots, ban.\n"),
    (
        concat!(
            "ensemble runs three whole-change investigators at once (two\n",
            "                               core lanes on Claude Opus and GPT, one ops lane on ",
            "Claude Haiku; --finder-models\n",
            "                               replaces them in turn)\n",
        ),
        concat!(
            "ensemble runs role lanes at once: core on Claude Opus (a large\n",
            "                               change may be partitioned), boundary on GPT, ",
            "integration on Claude Sonnet, ops on\n",
            "                               Claude Haiku; --finder-models replaces them in turn, ",
            "and a single default finder\n",
            "                               does not override the lanes)\n",
        ),
    ),
    (
        "investigators (default: the finder model)\n",
        concat!(
            "investigators (default: the finder model)\n",
            "  --finder-models <p/m,p/m>    review: the finder frames take these models in turn ",
            "(default: all on --model)\n",
        ),
    ),
    (
        "  install | uninstall ",
        concat!(
            "  eval <repo-dir>              Measure the reviewer on the repository's history: ",
            "review the commits later reverted or\n",
            "                               fixed, and as many others as controls, and report ",
            "how many it would have blocked\n",
            "  register [--repo owner/name] The failure-mode register: what went wrong in the ",
            "recorded reviews (rejected\n",
            "                               findings, drops, what was not checked, the hits of ",
            "the checks that caught their\n",
            "                               planted bug), and Loki rules proposed from review ",
            "rules findings keep citing (written\n",
            "                               to <agent dir>/autoreview/loki-proposals.json for ",
            "approval, never applied)\n",
            "  install | uninstall ",
        ),
    ),
    (
        "                               autoreview.deadlineSeconds, none)\n",
        concat!(
            "                               autoreview.deadlineSeconds, none)\n",
            "  --list                       eval: list the cases and review nothing (no model ",
            "calls)\n",
            "  --limit <n>                  eval: reverted and fix-inducing commits reviewed at ",
            "most (default 20)\n",
            "  --controls <n>               eval: other commits reviewed as controls (default: ",
            "as many as --limit)\n",
            "  --scan <n>                   eval: commits of history searched for cases (default ",
            "2000)\n",
            "  --only <sha,...>             eval: review only the cases whose commits start with ",
            "these\n",
            "  --labels <file>              eval: score recorded reviews against adjudicated ",
            "labels instead (no review, no model\n",
            "                               call); with <repo-dir>, check that each defect's fix ",
            "comes after its head\n",
            "  --packet                     eval --labels: print the blinded findings to label, ",
            "and score nothing\n",
        ),
    ),
];

/// Where the Rust review pipeline's verifier frames differ from the recorded TypeScript ones (recorded, Rust): a real
/// problem in code the change did not touch is confirmed as pre-existing (`introduced: "before"`, reported apart and
/// never blocking) instead of rejected.
pub(crate) const VERIFIER_EDITS: [(&str, &str); 5] = [
    (
        concat!(
            "- rejected: the cited code does not do what the claim says, code shown elsewhere ",
            "prevents the problem, the cited\n",
            "  line does not exist, or the claim concerns code this change did not touch. Also ",
            "rejected: a tests finding\n",
            "  whose named change an existing test shown would catch, or that names no such ",
            "change; a maintainability finding\n",
            "  without a problem that exists now; a finding that restates a trade-off the author ",
            "states and explains, unless\n",
            "  you can cite why that reasoning is wrong.",
        ),
        concat!(
            "- rejected: the cited code does not do what the claim says, code shown elsewhere ",
            "prevents the problem, or the cited\n",
            "  line does not exist. Also rejected: a tests finding whose named change an ",
            "existing test shown would catch, or\n",
            "  that names no such change; a maintainability finding without a problem that ",
            "exists now; a finding that restates\n",
            "  a trade-off the author states and explains, unless you can cite why that ",
            "reasoning is wrong.",
        ),
    ),
    (
        "false when it is shown (quote it).\n\nseverity:",
        concat!(
            "false when it is shown (quote it).\n",
            "\n",
            "introduced: \"this_change\" when the change adds the problem or makes it reachable; ",
            "\"before\" when the problem sits in\n",
            "code the change did not alter and would fail the same way without it. A real ",
            "problem that predates the change is\n",
            "confirmed with \"before\": it is reported apart, as pre-existing, and never blocks ",
            "the change.\n",
            "\n",
            "severity:",
        ),
    ),
    (
        r#""scenario_holds":{"enum":[true,false,"unknown"]},"#,
        concat!(
            r#""scenario_holds":{"enum":[true,false,"unknown"]},"#,
            r#""severity_reason":{"type":"string"},"#,
            r#""needs":{"type":"array","maxItems":3,"items":{"type":"string"}},"#,
            r#""introduced":{"enum":["this_change","before"]},"#,
        ),
    ),
    (
        "say what is missing.\n\nscenario_holds:",
        concat!(
            "say what is missing.\n",
            "\n",
            "needs: when the verdict is uncertain or scenario_holds is \"unknown\" because code ",
            "is missing (a caller, a later\n",
            "stage, a helper), name it: up to three repository paths, `path:line` places or ",
            "definition names. You are asked\n",
            "once more with that code.\n",
            "\n",
            "scenario_holds:",
        ),
    ),
    (
        "lower it when the evidence is weaker than the level claims.\n",
        concat!(
            "lower it when the evidence is weaker than the level claims.\n",
            "severity_reason: one sentence on why this level and not the one above or below it: ",
            "what limits the damage, or\n",
            "what makes the failure reachable (\"only the report is affected; apply writes the ",
            "manifest\").\n",
            "Rate the consequence when the scenario happens: what the user or operator ends up ",
            "with. Only protection quoted\n",
            "from the views lowers a level; \"a later stage may catch it\" with no such code ",
            "shown does not, so name that code\n",
            "in needs instead. When scenario_holds is true and the change removes or narrows ",
            "something the code did before for\n",
            "that input (a check, a rewrite, a hold), the level is at least medium, however rare ",
            "the input.\n",
        ),
    ),
];

/// Where the Rust investigator and finder frames differ from the recorded ones (recorded, Rust).
const INVESTIGATOR_EDITS: [(&str, &str); 23] = [
    (
        concat!(
            "necessary, not sufficient. Report what does not hold as findings, and in checked ",
            "what you verified to hold.",
        ),
        concat!(
            "necessary, not sufficient. Report what does not hold as findings, and in checked ",
            "what you verified to hold.\n",
            "Also audit deleted or replaced lines: for every guard, validation, error path or ",
            "invariant the diff removes,\n",
            "verify where the new code re-establishes it or whether callers/data can now break.",
        ),
    ),
    (
        concat!(
            "parametrize lists and fixtures elsewhere that lack the new cases; a public helper ",
            "tested only through another\n",
            "module; test files that are not collected.",
        ),
        concat!(
            "parametrize lists and fixtures elsewhere that lack the new cases; sync-vs-async ",
            "fire-and-forget races (a sync test\n",
            "asserting immediately on a side effect scheduled via create_task by a newly-async ",
            "collaborator); a public helper tested\n",
            "only through another module; test files that are not collected.",
        ),
    ),
    (
        concat!(
            "- Access control: new handlers, endpoints or commands that skip the authentication ",
            "or ownership checks their neighbours perform.\n",
            "- Secrets: keys, tokens or passwords written into code, config, tests, fixtures or ",
            "logs, or echoed in error messages.",
        ),
        concat!(
            "- Access control: new handlers, endpoints or commands that skip the authentication, ",
            "tenant-isolation or ownership checks their neighbours perform, or broadcast/fall ",
            "back across tenants when identity is unknown.\n",
            "- Secrets: keys, tokens or passwords written into code, config, tests, fixtures or ",
            "logs, or echoed in error messages; raw exception text (`str(exc)`) or internal ",
            "details returned verbatim in API error responses.",
        ),
    ),
    (
        concat!(
            "- Flakiness: sleeps, wall-clock time, unseeded randomness, network access, ordering ",
            "assumptions, state shared between tests.",
        ),
        concat!(
            "- Flakiness: sleeps, wall-clock time, unseeded randomness, network access, ordering ",
            "assumptions, state shared between tests.\n",
            "- Sync-vs-async dispatch races: asserting immediately on a side effect after a ",
            "synchronous TestClient/HTTP call when the injected or wrapped collaborator changed ",
            "from sync to async def and is scheduled via create_task or fire-and-forget without ",
            "awaiting or draining pending tasks.",
        ),
    ),
    (
        "each naming the file and line.\n- done:",
        concat!(
            "each naming the file and line; plus\n",
            "  one line for each owed check (T<n>) you made that holds or that does not apply, ",
            "starting with its id.\n",
            "- done:",
        ),
    ),
    (
        concat!(
            "Errors: check for swallowed exceptions and skipped cleanup. After a durable write, ",
            "trace the next fallible call. If it fails, what stays committed, what does the ",
            "caller see, and what will a retry read? Check rollback.",
        ),
        concat!(
            "Errors: check for swallowed exceptions, wrong HTTP/error status mappings (e.g. ",
            "not-found or validation errors mapped to 500/503), and skipped cleanup. After a ",
            "durable write, trace the next fallible call. If it fails, what stays committed, ",
            "what does the caller see, and what will a retry read? Check rollback and ",
            "compensation.",
        ),
    ),
    (
        concat!(
            "- Async and concurrency: a missing await, tasks or promises nobody waits for, ",
            "shared state changed without ordering, check-then-use races.\n",
            "- Contracts: a changed return type, signature, default or side effect that callers ",
            "visible in the view still depend on.",
        ),
        concat!(
            "- Async and concurrency: a missing await, tasks or promises nobody waits for, ",
            "blocking synchronous network/DB/SDK I/O directly inside an async handler/event loop ",
            "without offloading (e.g. to_thread), shared state changed without ordering, ",
            "check-then-use races.\n",
            "- Contracts: a changed return type, signature, default or side effect that callers ",
            "visible in the view still depend on; global config/env overrides that silently ",
            "shadow per-tenant or per-resource settings; renamed file paths, cache keys, or ",
            "schemas that strand existing data without migration.",
        ),
    ),
    (
        concat!(
            "- Data: integer division, overflow, float equality, time zones, text encodings, ",
            "mutated default or shared arguments.",
        ),
        concat!(
            "- Data: integer division, overflow, float equality, time zones, text encodings, ",
            "mutated default or shared arguments.\n",
            "- Removed behavior: for every line the diff deletes or replaces, name the invariant ",
            "or behavior it enforced and check where the new code re-establishes it (removed ",
            "guard, dropped error path, narrowed validation, deleted test case).\n",
            "- Wrappers and proxies: when adding or editing a cache, proxy, decorator or ",
            "adapter, verify every method routes to the wrapped delegate rather than back ",
            "through a registry, session or global (re-entrancy or recursion), and forwards all ",
            "methods callers use.",
        ),
    ),
    (
        concat!(
            "- Complexity: branches nested so deep that the next edit will likely break them; ",
            "dead or unreachable code left behind.",
        ),
        concat!(
            "- Complexity: branches nested so deep that the next edit will likely break them; ",
            "dead or unreachable code left behind, or Guard-and-Go patches that wrap obsolete ",
            "logic in a new conditional/fallback instead of deleting it (name the exact ",
            "line..end_line span to remove).\n",
            "- Altitude: prefer fixing the root cause in the underlying mechanism over layering ",
            "fragile special cases onto shared infrastructure.\n",
            "- Efficiency: redundant computation or repeated I/O, unbounded full-table scans or ",
            "unpaginated queries with post-read filtering, independent async/I/O operations run ",
            "sequentially, blocking work on startup or hot paths, or long-lived objects holding ",
            "closures that pin large enclosing scopes in memory.",
        ),
    ),
    (
        "  report a missing test for it.\n- consequence:",
        concat!(
            "  report a missing test for it. SQL CHECK constraints, triggers and migrations with ",
            "database tests ARE behaviours:\n",
            "  check that the tests actually exercise the new branch, lane or constraint.\n",
            "- consequence:",
        ),
    ),
    (
        concat!(
            "  {\"read\": {\"path\": \"...\", \"start\": 1, \"end\": 80}}   lines of a file (200 ",
            "at most)\n",
        ),
        concat!(
            "  {\"read\": {\"path\": \"...\", \"start\": 1, \"end\": 200}}   lines of a file ",
            "(400 at most)\n",
            "  {\"read_diff\": {\"path\": \"...\", \"start\": 1, \"end\": 400}}   rendered diff ",
            "hunks of a changed file (use for files past the diff cut)\n",
        ),
    ),
    (
        concat!(
            "  {\"recall\": {\"id\": \"r1.2\"}}   an earlier result in full again (after round 1 ",
            "they are listed by id, one line each)",
        ),
        concat!(
            "  {\"recall\": {\"id\": \"r1.2\"}}   an earlier result in full again (after round 1 ",
            "they are listed by id, one line each)\n",
            "  {\"probe\": {\"code\": \"...\"}}   run a tiny stdlib-only Python snippet (re, ",
            "json, math, collections, itertools, functools, string, difflib, statistics, ",
            "datetime; 5s cap, no fs/network) to test a regex, edge input or timing; print() ",
            "what you want to see",
        ),
    ),
    (
        concat!(
            "--- view 8: literal (317 chars) ---\n",
            "Evidence the investigator cites, as the host reads it at the reviewed commit (the ",
            "quoted lines were checked to be there):\n",
            "calc.py (cited line 12):\n",
            "    6 |     return result\n",
        ),
        concat!(
            "--- view 8: literal (492 chars) ---\n",
            "Evidence the investigator cites, as the host reads it at the reviewed commit (the ",
            "quoted lines were checked to be there):\n",
            "calc.py (cited line 12):\n",
            "    1 | def total(items):\n",
            "    2 |     \"\"\"Sum of item prices.\"\"\"\n",
            "    3 |     result = 0\n",
            "    4 |     for i in range(len(items) - 1):\n",
            "    5 |         result += items[i][\"price\"]\n",
            "    6 |     return result\n",
        ),
    ),
    (
        "- claim is one sentence; why and suggested_fix are at most three sentences each.",
        concat!(
            "- claim, why and suggested_fix together: 2 to 4 direct sentences. State the defect, ",
            "the evidence and the fix; no\n",
            "  preamble, hedging or restating the code.",
        ),
    ),
    (
        "\n- Public surface: renamed or removed exports",
        concat!(
            "\n",
            "- SQL and migrations: NULL three-valued logic, where `!=` or `NOT` predicates on ",
            "nullable columns silently drop NULL rows; migrations taking blocking locks without ",
            "CONCURRENTLY, lock_timeout or NOT VALID; destructive wipes; an Alembic ",
            "down_revision that forks into multiple heads.\n",
            "- Public surface: renamed or removed exports",
        ),
    ),
    (
        "onto shared infrastructure.\n- Efficiency:",
        concat!(
            "onto shared infrastructure.\n",
            "- Rolling deploys and dependency bumps: schema, enum or payload changes that break ",
            "older pods during a rolling deploy; a major-version dependency bump that drops or ",
            "renames modules or methods the repo still imports, or conflicts with a sibling hard ",
            "pin.\n",
            "- Containers, CI and IaC wiring: a multi-stage Dockerfile stage missing the COPY ",
            "for a package imported at startup, or base-image and lockfile skew; sibling ",
            "staging/prod workflows sharing one K8s secret, deployment, namespace, cluster or ",
            "storage prefix; action version skew across CI workflows or bash `grep -c ... || ",
            "echo 0` footguns; HCL `||`, `&&` or ternaries that do not short-circuit and index ",
            "into unset values; policy tests broken by config, Dockerfile or workflow edits.\n",
            "- Efficiency:",
        ),
    ),
    (
        "One or two sentences.\n  Required for critical and high",
        concat!(
            "One or two sentences.\n",
            "- claim, scenario and suggested_fix together: 2 to 4 direct sentences, no preamble, ",
            "hedging or restated code.\n",
            "  Required for critical and high",
        ),
    ),
    (
        concat!(
            "Contract (JSON schema): ",
            "{\"type\":\"array\",\"maxItems\":8,\"items\":{\"type\":\"object\",",
            "\"properties\":{\"file\":{\"type\":\"string\"},\"line\":{\"type\":\"integer\"},",
            "\"severity\"",
        ),
        concat!(
            "Contract (JSON schema): ",
            "{\"type\":\"array\",\"maxItems\":24,\"items\":{\"type\":\"object\",",
            "\"properties\":{\"file\":{\"type\":\"string\"},\"line\":{\"type\":\"integer\"},",
            "\"severity\"",
        ),
    ),
    (
        "identity is unknown.\n- Secrets:",
        concat!(
            "identity is unknown.\n",
            "- Client-trusted identity: a role, permission, policy, org or tenant id read from ",
            "the request body, query or headers instead of the authenticated token or session.\n",
            "- Secrets:",
        ),
    ),
    (
        "or disabled rate limits and checks that ship turned on.",
        concat!(
            "or disabled rate limits and checks that ship turned on.\n",
            "- IAM and policies: allow-then-deny policies whose denylist misses dangerous verb ",
            "families (Send*, Invoke*, Publish*, Execute*, Authorize*, Copy*, Decrypt*), overly ",
            "broad `*` or `?` wildcards, or cross-account log-prefix and bucket policies that do ",
            "not match.\n",
            "- Audit and PII: audit or SIEM events missing who, what, when or where; new routes ",
            "skipping the audit call their siblings make; logs writing PII, tokens or secrets in ",
            "plaintext.",
        ),
    ),
    (
        concat!(
            "- Assertions that cannot fail: checking a mock's own return value, only checking ",
            "that nothing raised, accepting snapshots wholesale.",
        ),
        concat!(
            "- Assertions that cannot fail: checking a mock's own return value, only checking ",
            "that nothing raised, accepting snapshots wholesale. Ask the mutation question: if ",
            "the behavior under test broke, would this assertion fail?",
        ),
    ),
    (
        "A finding here needs that input in its scenario.\n\nLevel,",
        concat!(
            "A finding here needs that input in its scenario. For a regex, parser,\n",
            "validator or pure helper, quote the exact pattern and input pair so a verifier can ",
            "replay it with a dependency-free\n",
            "`python3 -c` or `node -e` probe when the repository's tests cannot run offline. For ",
            "a request handler,\n",
            "check whether a role, permission, policy, org or tenant id that decides access ",
            "comes from the client's body, query\n",
            "or headers rather than the authenticated token or session.\n",
            "\n",
            "Level,",
        ),
    ),
    (
        "that satisfies this JSON schema: {\"type\":\"array\",\"maxItems\":8,",
        "that satisfies this JSON schema: {\"type\":\"array\",\"maxItems\":24,",
    ),
];

/// `value` with [`VERIFIER_EDITS`] and [`INVESTIGATOR_EDITS`] made in every string it holds.
pub(crate) fn with_rust_verifier(value: &mut Value) {
    match value {
        Value::String(text) => {
            for (recorded, rust) in VERIFIER_EDITS.into_iter().chain(INVESTIGATOR_EDITS) {
                if text.contains(recorded) {
                    *text = text.replace(recorded, rust);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(with_rust_verifier),
        Value::Object(map) => map.values_mut().for_each(with_rust_verifier),
        _ => {}
    }
}

/// Known difference: the engine's rejected candidate records postdate the recording. Emitted, they are typed, one per
/// rejection; absent when nothing was rejected. They are removed before the recorded comparison.
pub(crate) fn strip_rejected_records(name: &str, stdout: &mut Value) {
    let Some(dropped) = stdout.get_mut("dropped").and_then(Value::as_object_mut) else {
        return;
    };
    let rejected = dropped["rejected"].as_u64().unwrap();
    let records = dropped.remove("rejectedFindings");
    if rejected == 0 {
        assert!(records.is_none(), "{name}: records without a rejection");
        return;
    }
    let records = records.unwrap_or_else(|| panic!("{name}: {rejected} rejected, no records"));
    let records = records.as_array().unwrap();
    assert_eq!(
        records.len() as u64,
        rejected,
        "{name}: one record per rejected candidate"
    );
    for record in records {
        assert!(
            record["file"].is_string() && record["line"].is_u64(),
            "{name}: {record}"
        );
        assert!(
            record["claim"].as_str().is_some_and(|claim| !claim.is_empty()),
            "{name}: {record}"
        );
        assert!(
            record["source"].is_string() && record["evidence"].is_string(),
            "{name}: {record}"
        );
    }
}

const FAST_FINDING_VIEWS: &str = concat!(
    "--- view 5: literal (271 chars) ---\n",
    "=== Finding 2 of 3 ===\n",
    "Finding:\n",
    "{\n",
    " \"file\": \"calc.py\",\n",
    " \"line\": 12,\n",
    " \"category\": \"correctness\",\n",
    " \"claim\": \"average() divides by zero.\",\n",
    " \"why\": \"count may be 0.\",\n",
    " \"scenario\": \"average([], 0) raises ZeroDivisionError.\",\n",
    " \"suggested_fix\": \"Guard it.\",\n",
    " \"severity\": \"high\"\n",
    "}\n",
    "--- end of view 5 ---\n",
    "\n",
    "--- view 6: literal (416 chars) ---\n",
    "Source of calc.py around line 12 (> marks the cited line):\n",
    "     1 | def total(items):\n",
    "     2 |     \"\"\"Sum of item prices.\"\"\"\n",
    "     3 |     result = 0\n",
    "     4 |     for i in range(len(items) - 1):\n",
    "     5 |         result += items[i][\"price\"]\n",
    "     6 |     return result\n",
    "     7 | \n",
    "     8 | \n",
    "     9 | def average(items, count):\n",
    "    10 |     if count == 0:\n",
    "    11 |         return 0\n",
    ">   12 |     return total(items) / count\n",
    "--- end of view 6 ---\n",
    "\n",
    "--- view 7: literal (293 chars) ---\n",
    "Diff hunk (calc.py, new-file line numbers):\n",
    "    1   def total(items):\n",
    "    2       \"\"\"Sum of item prices.\"\"\"\n",
    "    3       result = 0\n",
    "      -     for i in range(len(items)):\n",
    "    4 +     for i in range(len(items) - 1):\n",
    "    5           result += items[i][\"price\"]\n",
    "    6       return result\n",
    "    7   \n",
    "--- end of view 7 ---\n",
    "\n",
);

fn shift_view_numbers(mut text: String) -> String {
    for view in (5..=8).rev() {
        let (from, to) = (format!("--- view {view}: "), format!("--- view {}: ", view + 3));
        text = text.replace(&from, &to);
        let (from, to) = (
            format!("--- end of view {view} ---"),
            format!("--- end of view {} ---", view + 3),
        );
        text = text.replace(&from, &to);
    }
    text
}

fn with_fast_finding_unmerged(value: &mut Value) {
    match value {
        Value::String(text) if text.contains("=== Finding 1 of 2 ===") => {
            let renumbered = text.replace("=== Finding 1 of 2 ===", "=== Finding 1 of 3 ===");
            let edited = shift_view_numbers(renumbered);
            let deep = "--- view 8: literal (380 chars) ---\n=== Finding 2 of 2 ===";
            assert!(
                edited.contains(deep),
                "the recorded verifier request has no second finding"
            );
            *text = edited.replace(
                deep,
                &format!("{FAST_FINDING_VIEWS}--- view 8: literal (380 chars) ---\n=== Finding 3 of 3 ==="),
            );
        }
        Value::Array(items) => items.iter_mut().for_each(with_fast_finding_unmerged),
        Value::Object(map) => map.values_mut().for_each(with_fast_finding_unmerged),
        _ => {}
    }
}

/// Known difference: twins need similar claims (b25b71c4), so the fast finding stays and the verifier rejects it.
pub(super) fn expect_fast_finding_unmerged(expected: &mut Value) {
    let dropped = &mut expected["stdout"]["dropped"];
    assert_eq!(
        (dropped["rejected"].as_i64(), dropped["duplicates"].as_i64()),
        (Some(0), Some(1))
    );
    assert_eq!(dropped["duplicateOf"][0]["stage"], "fast-into-deep");
    *dropped = json!({"rejected": 1, "duplicates": 0, "generic": 0, "refutedByTest": 0, "duplicateOf": []});
    with_fast_finding_unmerged(&mut expected["requests"]);
}

/// Known difference: a budgeted frame is capped by the inference ceiling, not its estimate (f8ce1fa5).
pub(super) fn expect_uncapped_frames(wanted: &mut [Value]) {
    for want in wanted.iter_mut() {
        let cap = want["max_completion_tokens"].as_i64().unwrap();
        assert!((8_000..9_000).contains(&cap), "fast: recorded cap {cap}");
        want["max_completion_tokens"] = 16_384.into();
    }
    super::sort_by_json(wanted);
}
