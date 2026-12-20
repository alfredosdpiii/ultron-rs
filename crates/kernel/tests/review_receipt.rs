//! `/review` ship receipt, review rounds, lessons, reuse, contracts, deep exploration, budget,
//! and convention checks run inside a real kernel against temporary git repositories.

use std::path::Path;
use std::sync::Arc;

use kernel::{HostHandler, Kernel, Signal, Status};
use ultron_json::{JsonMap, JsonValue};

use crate::common::{TempDir, json_arr, json_obj, runtime_path, test_options};

fn git(cwd: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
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
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn new_kernel() -> Kernel {
    let handler: Arc<dyn HostHandler> =
        Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null));
    Kernel::new(
        test_options(env!("CARGO_MANIFEST_DIR"), runtime_path()),
        handler,
    )
    .unwrap()
}

fn run_json(kernel: &Kernel, lines: &[&str]) -> JsonValue {
    let result = kernel.execute(&lines.join("\n"), None, None).unwrap();
    assert_eq!(result.status, Status::Ok, "{result:?}");
    ultron_json::parse(result.stdout.trim()).unwrap()
}

fn str_field<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("{key}: {value}"))
}

#[test]
fn review_receipt_committed_tree_only() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-receipt");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join("a.py"), "one\n").unwrap();
    git(dir, &["add", "a.py"]);
    git(dir, &["commit", "-qm", "one"]);
    let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, os, review_api as r",
            &d_line,
            "receipt = os.path.join(d, '.git', 'ultron-review', 'receipt.json')",
            "def read_receipt():",
            "    return json.load(open(receipt)) if os.path.exists(receipt) else None",
            "def error(call):",
            "    try:",
            "        return call()",
            "    except r.ReviewError as e:",
            "        return 'error: ' + str(e)",
            "out = {'no_review': error(lambda: r.waive('why', cwd=d))}",
            "clean = await r.run(rlm, '--model fake/model', cwd=d)",
            "out['clean_report'] = clean.report",
            "out['clean'] = read_receipt()",
            "out['empty_reason'] = error(lambda: r.waive('  ', cwd=d))",
            "out['waived'] = r.waive('a follow-up', cwd=d)",
            "out['after_waive'] = read_receipt()",
            "os.remove(receipt)",
            "partial = await r.run(rlm, '--model fake/model --only bugs', cwd=d)",
            "out['only_bugs'] = read_receipt()",
            "open(os.path.join(d, 'a.py'), 'w').write('two\\n')",
            "scope = r.resolve_scope(r.parse_args('', {}), d)",
            "out['dirty'] = r._write_receipt(r.Git(d), scope, r.parse_args('', {}), 0, False)",
            "out['dirty_receipt'] = read_receipt()",
            "class Fake:",
            "    async def infer(self, task, context, **kwargs):",
            "        return ['add Okta login', 'reformat the audit module']",
            "class Broken:",
            "    async def infer(self, task, context, **kwargs):",
            "        raise RuntimeError('no model')",
            "out['purposes'] = await r._purposes(Fake(), [], [], None)",
            "out['no_purposes'] = await r._purposes(Broken(), [], [], None)",
            "args = dict(label='main', files=[], reviewers=[], confirmed=[], uncertain=[],",
            "            rejected=[], stats={}, not_checked=[], read_file=lambda name: None)",
            "out['report'] = r.render_report(**args, purposes=out['purposes'])",
            "class Bridge:",
            "    async def request(self, kind, payload):",
            "        if payload['scope'] == 'project':",
            "            raise RuntimeError('memory is off')",
            "        return {'results': [",
            "            {'text': 'Review lesson: a failed cache clear skipped the token delete.'},",
            "            {'text': 'The user likes short answers.'}, 'junk']}",
            "class WithMemory:",
            "    _bridge = Bridge()",
            "lessons = await r._lessons(WithMemory())",
            "out['lessons'] = lessons",
            "out['no_memory'] = await r._lessons(object())",
            "sixth = r.lessons_reviewer(lessons)",
            "chunks, _ = r.build_chunks(scope.files, scope.read_file)",
            "plan = r.plan_find(chunks, [*r.parse_args('', {}).reviewers, sixth], 100000)",
            "out['frames'] = [reviewer.key for reviewer, _ in plan['frames']]",
            "out['task'] = r.finder_task(sixth)",
            "print(json.dumps(out))",
        ],
    );

    assert_eq!(
        str_field(&out, "no_review"),
        "error: no review of the committed tree to waive: run the review first"
    );
    let clean = out.get("clean").unwrap();
    assert_eq!(clean.get("tree").and_then(JsonValue::as_str), Some(tree.as_str()));
    assert_eq!(clean.get("confirmed").and_then(JsonValue::as_u64), Some(0));
    assert_eq!(clean.get("incomplete").and_then(JsonValue::as_bool), Some(false));
    assert_eq!(clean.get("waived"), Some(&JsonValue::Null));
    let clean_report = str_field(&out, "clean_report");
    assert!(
        clean_report.contains(&format!("Ship receipt written for tree {}.", &tree[..8])),
        "{clean_report}"
    );
    assert_eq!(
        str_field(&out, "empty_reason"),
        "error: waive needs the reason the findings may ship"
    );
    let after_waive = out.get("after_waive").unwrap();
    assert_eq!(after_waive.get("waived").and_then(JsonValue::as_str), Some("a follow-up"));
    assert_eq!(after_waive.get("tree").and_then(JsonValue::as_str), Some(tree.as_str()));
    assert_eq!(out.get("only_bugs"), Some(&JsonValue::Null));
    assert_eq!(
        str_field(&out, "dirty"),
        "No ship receipt: tracked files have uncommitted changes. Commit, then review again."
    );
    assert_eq!(out.get("dirty_receipt"), Some(&JsonValue::Null));

    let lesson = "Review lesson: a failed cache clear skipped the token delete.";
    assert_eq!(out.get("lessons"), Some(&json_arr([JsonValue::from(lesson)])));
    assert_eq!(out.get("no_memory"), Some(&json_arr([])));
    let frames = out.get("frames").unwrap().as_array().unwrap();
    assert_eq!(frames.last().and_then(JsonValue::as_str), Some("lessons"));
    assert!(str_field(&out, "task").contains(&format!("- {lesson}")));
    assert_eq!(out.get("no_purposes"), Some(&json_arr([])));

    let report = str_field(&out, "report");
    assert!(report.contains(
        "## Purposes of this change (2)\n\n- add Okta login\n- reformat the audit module\n"
    ));
    assert!(report.contains("must name each one"));
}

#[test]
fn review_rounds_counted_per_branch() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-rounds");
    let dir = repo.path();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("a.py"), "one\n").unwrap();
    git(dir, &["add", "a.py"]);
    git(dir, &["commit", "-qm", "one"]);
    git(dir, &["checkout", "-qb", "feature"]);
    let d_line = format!("d = {:?}", dir.display().to_string());
    let rounds = run_json(
        &kernel,
        &[
            "import json, os, subprocess, review_api as r",
            &d_line,
            "receipt = os.path.join(d, '.git', 'ultron-review', 'receipt.json')",
            "def commit(text, branch=None):",
            "    if branch:",
            "        subprocess.run(['git', 'checkout', '-qb', branch, 'main'], cwd=d, check=True)",
            "    open(os.path.join(d, 'a.py'), 'w').write(text)",
            "    subprocess.run(['git', '-c', 'user.name=t', '-c', 'user.email=t@x',",
            "                    '-c', 'commit.gpgsign=false', 'commit', '-qam', text],",
            "                   cwd=d, check=True)",
            "def review(confirmed=1):",
            "    options = r.parse_args('', {})",
            "    r._write_receipt(r.Git(d), r.resolve_scope(options, d), options, confirmed, False)",
            "    return json.load(open(receipt))['round']",
            "out = []",
            "commit('two\\n')",
            "out.append(review())",
            "out.append(review())",
            "commit('three\\n')",
            "out.append(review())",
            "commit('four\\n')",
            "out.append(review())",
            "commit('five\\n', branch='other')",
            "out.append(review())",
            "data = json.load(open(receipt))",
            "del data['round']",
            "json.dump(data, open(receipt, 'w'))",
            "commit('six\\n')",
            "out.append(review())",
            "print(json.dumps(out))",
        ],
    );
    assert_eq!(
        rounds,
        json_arr([1, 1, 2, 3, 1, 2].map(JsonValue::from))
    );
}

#[test]
fn review_lesson_kept_once() {
    let kernel = new_kernel();
    let out = run_json(
        &kernel,
        &[
            "import json, review_api as r",
            "class Memory:",
            "    def __init__(self, kept):",
            "        self.kept, self.proposed = kept, []",
            "    async def prepare(self, query, *, scope):",
            "        return {'results': [{'memoryId': f'm{n}', 'text': text}",
            "                            for n, text in enumerate(self.kept)]}",
            "    async def propose(self, text, evidence, **fields):",
            "        self.proposed.append([text, fields['scope'], fields['key']])",
            "        return {'id': 'new'}",
            "class Judge:",
            "    def __init__(self, same, settled=True):",
            "        self.same, self.settled, self.asked = same, settled, []",
            "    async def decide(self, state, questions, kind=None):",
            "        self.asked.append([state, kind, len(questions)])",
            "        answers = {name: {'value': self.same in q['instructions']}",
            "                   for name, q in questions.items()}",
            "        rung = 'first' if self.settled else 'review'",
            "        return {'settled': self.settled, 'answers': answers, 'rung': rung}",
            "kept = ['Review lesson: errors were mapped to success.',",
            "        'The user likes short answers.',",
            "        'Review lesson: tests pass with the guard removed.']",
            "new = 'Review lesson: a  test still passes when the guard is deleted.'",
            "ref = [{'ref': 'https://example.invalid/pull/1'}]",
            "out = {}",
            "mem, jdg = Memory(kept), Judge('guard removed')",
            "out['duplicate'] = await r.keep_lesson(mem, jdg, new, ref, key='review-lesson-tests')",
            "out['duplicate_proposed'], out['asked'] = mem.proposed, jdg.asked",
            "mem = Memory(kept)",
            "out['new'] = await r.keep_lesson(mem, Judge('nothing alike'), new, ref,",
            "                                 key='review-lesson-tests')",
            "out['new_proposed'] = mem.proposed",
            "mem = Memory(kept)",
            "out['unsure'] = await r.keep_lesson(mem, Judge('guard removed', settled=False),",
            "                                    new, ref)",
            "out['unsure_proposed'] = mem.proposed",
            "mem, jdg = Memory([]), Judge('x')",
            "out['first'] = await r.keep_lesson(mem, jdg, new, ref)",
            "out['first_asked'] = jdg.asked",
            "try:",
            "    await r.keep_lesson(mem, jdg, 'Tests are good.', ref)",
            "except r.ReviewError as e:",
            "    out['unmarked'] = str(e)",
            "print(json.dumps(out))",
        ],
    );
    let new = "Review lesson: a test still passes when the guard is deleted.";
    assert_eq!(
        out.get("duplicate"),
        Some(&json_obj([
            ("kept", JsonValue::from(false)),
            (
                "duplicate_of",
                json_obj([
                    ("id", JsonValue::from("m2")),
                    (
                        "text",
                        JsonValue::from("Review lesson: tests pass with the guard removed."),
                    ),
                ]),
            ),
        ]))
    );
    assert_eq!(out.get("duplicate_proposed"), Some(&json_arr([])));
    assert_eq!(
        out.get("asked"),
        Some(&json_arr([json_arr([
            JsonValue::from(format!("Candidate: {new}")),
            JsonValue::from("review.lesson"),
            JsonValue::from(2),
        ])]))
    );
    assert_eq!(
        out.get("new"),
        Some(&json_obj([
            ("kept", JsonValue::from(true)),
            ("id", JsonValue::from("new")),
        ]))
    );
    assert_eq!(
        out.get("new_proposed"),
        Some(&json_arr([json_arr([
            JsonValue::from(new),
            JsonValue::from("global"),
            JsonValue::from("review-lesson-tests"),
        ])]))
    );
    assert_eq!(
        out.get("unsure"),
        Some(&json_obj([
            ("kept", JsonValue::from(false)),
            ("unsure", JsonValue::from("review")),
        ]))
    );
    assert_eq!(out.get("unsure_proposed"), Some(&json_arr([])));
    assert_eq!(
        out.get("first").and_then(|f| f.get("kept")).and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(out.get("first_asked"), Some(&json_arr([])));
    assert_eq!(
        str_field(&out, "unmarked"),
        "a review lesson starts with 'Review lesson:'"
    );
}

#[test]
fn review_checks_reuse_inventory() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-reuse");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    let old = concat!(
        "def parse_money(text):\n",
        "    cents = text.replace('$', '')\n",
        "    return int(float(cents) * 100)\n",
    );
    std::fs::write(dir.join("money.py"), old).unwrap();
    std::fs::write(dir.join("notes.py"), "limit = 1\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);

    let new = concat!(
        "def parse_money_text(value):\n",
        "    cleaned = value.replace('$', '')\n",
        "    return int(float(cleaned) * 100)\n\n\n",
        "def total(rows):\n",
        "    # legacy rows carry strings: fall back to parsing them\n",
        "    return sum(parse_money_text(row) for row in rows)\n",
    );
    std::fs::write(dir.join("totals.py"), new).unwrap();
    std::fs::write(dir.join("notes.py"), "limit = 2\n").unwrap();
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, review_api as r",
            &d_line,
            "scope = r.resolve_scope(r.parse_args('', {}), d)",
            "inventory, inv_notes = r.reuse_inventory(r.Git(d), scope)",
            "out = {'files': sorted(inventory),",
            "       'entries': '\\n'.join(inventory.get('totals.py', [])), 'notes': inv_notes}",
            "reviewer = r.reuse_reviewer(inventory)",
            "chunks, _ = r.build_chunks(scope.files, scope.read_file)",
            "plan = r.plan_find(chunks, [*r.parse_args('', {}).reviewers, reviewer], 100000)",
            "out['reuse_frames'] = [c.path for item, c in plan['frames'] if item.key == 'reuse']",
            "out['task'] = r.finder_task(reviewer)",
            "finding = {'line': 1, 'severity': 'minor', 'category': 'duplication',",
            "           'confidence': 0.9, 'claim': 'parse_money_text repeats parse_money',",
            "           'why': 'a fix to one misses the other',",
            "           'suggested_fix': 'call parse_money'}",
            "class Fake:",
            "    def __init__(self):",
            "        self.tasks, self.views = [], []",
            "    async def map(self, tasks, items, **kwargs):",
            "        if isinstance(tasks, str):",
            "            self.views += items",
            "            return [{'verdict': 'confirmed',",
            "                     'evidence': '`def parse_money_text(value):` repeats money.py'}",
            "                    for _ in items]",
            "        self.tasks += tasks",
            "        return [[finding] if 'Reuse and compatibility' in task",
            "                and 'File: totals.py' in item else []",
            "                for task, item in zip(tasks, items)]",
            "    async def infer(self, task, context, **kwargs):",
            "        return []",
            "fake = Fake()",
            "out['report'] = (await r.run(fake, '--model fake/model', cwd=d)).report",
            "out['reuse_tasks'] = sum('Reuse and compatibility' in t for t in fake.tasks)",
            "out['verifier_views'] = fake.views",
            "fake = Fake()",
            "await r.run(fake, '--model fake/model --only bugs', cwd=d)",
            "out['only_bugs'] = sum('Reuse and compatibility' in t for t in fake.tasks)",
            "print(json.dumps(out))",
        ],
    );

    assert_eq!(out.get("files"), Some(&json_arr([JsonValue::from("totals.py")])));
    let entries = str_field(&out, "entries");
    assert!(entries.contains("totals.py:1 new `parse_money_text`"), "{entries}");
    assert!(entries.contains("money.py:1: def parse_money(text):"), "{entries}");
    assert!(entries.contains("return int(float(cents) * 100)"), "{entries}");
    assert!(entries.contains("totals.py:7 "), "{entries}");
    assert!(!entries.contains("`total`"), "{entries}");
    assert_eq!(out.get("notes"), Some(&json_arr([])));

    assert_eq!(
        out.get("reuse_frames"),
        Some(&json_arr([JsonValue::from("totals.py")]))
    );
    assert!(str_field(&out, "task").contains("money.py:1: def parse_money(text):"));
    assert_eq!(out.get("reuse_tasks").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(out.get("only_bugs").and_then(JsonValue::as_u64), Some(0));

    let views = out
        .get("verifier_views")
        .and_then(|v| v.get_index(0))
        .and_then(JsonValue::as_array)
        .unwrap();
    assert!(
        views
            .iter()
            .any(|v| v.as_str().unwrap().contains("money.py:1: def parse_money(text):"))
    );
    assert!(str_field(&out, "report").contains("parse_money_text repeats parse_money"));
}

#[test]
fn review_reads_code_change_talks_to() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-contract");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    let server = concat!(
        "@app.post(\"/hitl/approve\")\n",
        "async def approve(request):\n",
        "    record(request)\n",
        "    if overruled:\n",
        "        return {\"success\": True, \"status\": \"DENIED\"}\n",
        "    return {\"success\": True, \"status\": \"APPROVED\"}\n",
    );
    std::fs::write(dir.join("server.py"), server).unwrap();

    let old = concat!(
        "const reply = await post(\"/hitl/approve\", body);\n",
        "if (reply.status === \"DENIED\") showOverruled();\n",
    );
    std::fs::write(dir.join("old_page.js"), old).unwrap();

    let hooks = concat!(
        "def use_console_data():\n",
        "    data = None  # cleared when a load fails\n",
        "    return data\n",
    );
    std::fs::write(dir.join("hooks.py"), hooks).unwrap();

    std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();
    let ci = concat!(
        "jobs:\n  lint:\n    steps:\n      - run: pip install ruff\n",
        "      - run: ruff check backend/\n      - run: ruff format --check backend/\n",
    );
    std::fs::write(dir.join(".github/workflows/ci.yml"), ci).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);

    let page = concat!(
        "export function approve(body) {\n",
        "  return post(\"/hitl/approve\", body).then(() => \"approved\");\n",
        "}\n",
    );
    std::fs::write(dir.join("page.js"), page).unwrap();
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, review_api as r",
            &d_line,
            "scope = r.resolve_scope(r.parse_args('', {}), d)",
            "inventory, inv_notes = r.contract_inventory(r.Git(d), scope)",
            "out = {'files': sorted(inventory),",
            "       'entries': '\\n'.join(inventory.get('page.js', [])), 'notes': inv_notes}",
            "reviewer = r.contract_reviewer(inventory)",
            "chunks, _ = r.build_chunks(scope.files, scope.read_file)",
            "plan = r.plan_find(chunks, [*r.parse_args('', {}).reviewers, reviewer], 100000)",
            "out['frames'] = [c.path for item, c in plan['frames'] if item.key == 'contract']",
            "finding = {'line': 2, 'severity': 'minor', 'category': 'correctness',",
            "           'confidence': 0.9, 'claim': 'the pane goes blank after a failed reload',",
            "           'why': 'the hook clears its data', 'suggested_fix': 'keep the last data'}",
            "class Fake:",
            "    def __init__(self, sure):",
            "        self.sure, self.asks = sure, []",
            "    async def map(self, tasks, items, **kwargs):",
            "        if not isinstance(tasks, str):",
            "            return [[finding] if 'Correctness' in task else [] for task in tasks]",
            "        self.asks.append(items)",
            "        if self.sure and any('cleared when a load fails' in v for v in items[0]):",
            "            return [{'verdict': 'confirmed',",
            "                     'evidence': '`data = None  # cleared when a load fails`'}]",
            "        return [{'verdict': 'uncertain',",
            "                 'evidence': 'use_console_data is not in the views',",
            "                 'needs': ['use_console_data']} for _ in items]",
            "    async def infer(self, task, context, **kwargs):",
            "        return []",
            "fake = Fake(True)",
            "out['report'] = (await r.run(fake, '--model fake/model', cwd=d)).report",
            "out['asks'] = len(fake.asks)",
            "out['second'] = fake.asks[1][0]",
            "out['receipt'] = json.loads(open(r._receipt_path(r.Git(d))).read())",
            "fake = Fake(False)",
            "out['unsure'] = (await r.run(fake, '--model fake/model', cwd=d)).report",
            "out['unsure_asks'] = len(fake.asks)",
            "print(json.dumps(out))",
        ],
    );

    assert_eq!(out.get("files"), Some(&json_arr([JsonValue::from("page.js")])));
    let entries = str_field(&out, "entries");
    assert!(entries.contains("server.py:1"), "{entries}");
    assert!(entries.contains("\"status\": \"DENIED\""), "{entries}");
    assert!(entries.contains("old_page.js:1"), "{entries}");
    assert!(entries.contains("showOverruled"), "{entries}");
    assert_eq!(out.get("frames"), Some(&json_arr([JsonValue::from("page.js")])));
    assert_eq!(out.get("asks").and_then(JsonValue::as_u64), Some(2));
    let second = out.get("second").unwrap().as_array().unwrap();
    assert!(second.iter().any(|v| {
        let text = v.as_str().unwrap();
        text.contains("hooks.py:1") && text.contains("cleared when")
    }));

    let report = str_field(&out, "report");
    assert!(report.contains("## Minor (1)"), "{report}");
    assert!(!report.contains("## Uncertain"), "{report}");

    let receipt = out.get("receipt").unwrap();
    assert_eq!(receipt.get("confirmed").and_then(JsonValue::as_u64), Some(0));
    assert_eq!(receipt.get("minor").and_then(JsonValue::as_u64), Some(1));
    assert!(report.contains("`ruff format --check backend/`"), "{report}");
    assert!(!report.contains("pip install"), "{report}");

    assert_eq!(out.get("unsure_asks").and_then(JsonValue::as_u64), Some(2));
    let unsure = str_field(&out, "unsure");
    assert!(unsure.contains("## Uncertain, not confirmed (1)"), "{unsure}");
    assert!(unsure.contains("read the code it names"), "{unsure}");
}

#[test]
fn review_sends_children_past_diff() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-deep");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    let server = concat!(
        "@app.post(\"/hitl/approve\")\n",
        "async def approve(request):\n",
        "    if overruled:\n",
        "        return {\"success\": True, \"status\": \"DENIED\"}\n",
        "    return {\"success\": True, \"status\": \"APPROVED\"}\n",
    );
    std::fs::write(dir.join("server.py"), server).unwrap();

    let old = concat!(
        "const reply = await decide(body);\n",
        "if (reply.status === \"DENIED\") showOverruled();\n",
    );
    std::fs::write(dir.join("old_page.js"), old).unwrap();

    let hooks = concat!(
        "def use_console_data():\n",
        "    data = None  # cleared when a load fails\n",
        "    return data\n",
    );
    std::fs::write(dir.join("hooks.py"), hooks).unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);

    let page = concat!(
        "export function approve(body) {\n",
        "  return post(\"/hitl/approve\", body).then(() => \"approved\");\n",
        "}\n",
    );
    std::fs::write(dir.join("page.js"), page).unwrap();
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, review_api as r, spec_api",
            &d_line,
            "spec_api.write('Approvals page', 'Approve from the new page.',",
            "               ['The page approves a request.'], cwd=d)",
            "found = {'findings': [{'line': 2, 'severity': 'major', 'category': 'correctness',",
            "    'confidence': 0.9, 'claim': 'an overruled approval is announced as approved',",
            "    'why': 'old_page.js:2 handles DENIED', 'suggested_fix': 'read reply.status',",
            "    'read': ['old_page.js:2']}]}",
            "class Fake:",
            "    def __init__(self):",
            "        self.spawned, self.asks = [], []",
            "    async def spawn(self, brief, **kwargs):",
            "        self.spawned.append((brief, kwargs))",
            "        return kwargs['name']",
            "    async def results(self, handles):",
            "        verdict = {'verdict': 'confirmed',",
            "                   'evidence': 'export function approve(body) { drops the status'}",
            "        return {'running': [], 'results': [{'id': h, 'result': {'status': 'succeeded',",
            "                'value': json.dumps(found if h.startswith('review-explore')",
            "                else verdict)}} for h in handles]}",
            "    async def map(self, tasks, items, **kwargs):",
            "        if not isinstance(tasks, str):",
            "            return [[] for _ in tasks]",
            "        self.asks.append(items)",
            "        asked = '\\n'.join(items[0]).partition('Code you asked for:')[2]",
            "        if 'hooks.py:1' in asked:",
            "            return [{'verdict': 'uncertain', 'evidence': 'cannot tell'}]",
            "        need = 'hooks.py' if 'server.py:1' in asked else 'server.py'",
            "        return [{'verdict': 'uncertain', 'evidence': 'not in views', 'needs': [need]}]",
            "    async def infer(self, task, context, **kwargs):",
            "        return []",
            "fake = Fake()",
            "out = {'report': (await r.run(fake, '', cwd=d)).report}",
            "out['names'] = [kwargs['name'] for _, kwargs in fake.spawned]",
            "out['models'] = [kwargs.get('model') for _, kwargs in fake.spawned]",
            "out['brief'] = fake.spawned[0][0]",
            "out['asks'] = len(fake.asks)",
            "out['first'] = fake.asks[0][0]",
            "out['last'] = fake.asks[-1][0]",
            "out['receipt'] = json.loads(open(r._receipt_path(r.Git(d))).read())",
            "out['spec'] = spec_api.read(cwd=d)",
            "await r.run(Fake(), '', cwd=d)",
            "out['spec_again'] = spec_api.read(cwd=d)",
            "out['revised'] = spec_api.write('Approvals page', 'Approve.', ['The page approves.'],",
            "                                cwd=d, revise='wording')",
            "fake = Fake()",
            "await r.run(fake, '--deep=0', cwd=d)",
            "out['off'] = len(fake.spawned)",
            "print(json.dumps(out))",
        ],
    );

    assert_eq!(
        out.get("names"),
        Some(&json_arr([
            JsonValue::from("review-explore-1"),
            JsonValue::from("review-check-1"),
        ]))
    );
    assert_eq!(
        out.get("models"),
        Some(&json_arr([JsonValue::Null, JsonValue::Null]))
    );
    let brief = str_field(&out, "brief");
    assert!(brief.contains("page.js") && brief.contains("/hitl/approve"), "{brief}");
    assert!(brief.contains("replaces") && brief.contains("Do not run tests"), "{brief}");

    let first = out.get("first").unwrap().as_array().unwrap();
    assert!(first.iter().any(|v| v.as_str().unwrap().contains("showOverruled")));
    assert_eq!(out.get("asks").and_then(JsonValue::as_u64), Some(3));

    let last: String = out
        .get("last")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(last.contains("server.py:1") && last.contains("hooks.py:1"), "{last}");

    let report = str_field(&out, "report");
    assert!(report.contains("## Major (1)"), "{report}");
    assert!(report.contains("an overruled approval is announced as approved"), "{report}");
    assert!(report.contains("2 sub-agents"), "{report}");
    assert_eq!(
        out.get("receipt").and_then(|r| r.get("confirmed")).and_then(JsonValue::as_u64),
        Some(1)
    );
    let spec = str_field(&out, "spec");
    assert!(
        spec.contains("- pending A2 ")
            && spec.contains("`/hitl/approve`")
            && spec.contains("server.py:1"),
        "{spec}"
    );
    assert!(report.contains("A2"), "{report}");
    assert_eq!(str_field(&out, "spec_again").matches("/hitl/approve").count(), 1);
    assert!(str_field(&out, "revised").contains("`/hitl/approve`"));
    assert_eq!(out.get("off").and_then(JsonValue::as_u64), Some(0));
}

#[test]
fn review_budget_grows_with_change() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-budget");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    for file in 0..30 {
        std::fs::write(dir.join(format!("m{file}.py")), "x = 0\n").unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "one"]);
    for file in 0..30 {
        let body: String = (0..400)
            .map(|line| format!("value_{file}_{line} = compute({line})\n"))
            .collect();
        std::fs::write(dir.join(format!("m{file}.py")), body).unwrap();
    }
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, review_api as r",
            &d_line,
            "class Fake:",
            "    def __init__(self):",
            "        self.budgets = []",
            "    async def map(self, tasks, items, **kwargs):",
            "        self.budgets.append(kwargs['budget'].tokens)",
            "        return [[] for _ in items]",
            "    async def infer(self, task, context, **kwargs):",
            "        return []",
            "out = {'plan': (await r.run(Fake(), '--plan', cwd=d)).report}",
            "out['capped'] = (await r.run(Fake(), '--plan --budget 300k', cwd=d)).report",
            "out['paths'] = (await r.run(Fake(), '--plan m0.py m1.py', cwd=d)).report",
            "fake = Fake()",
            "out['report'] = (await r.run(fake, '--model fake/model --deep=0', cwd=d)).report",
            "out['budgets'] = fake.budgets",
            "print(json.dumps(out))",
        ],
    );

    assert!(!str_field(&out, "plan").contains("over budget"));
    let first_budget = out
        .get("budgets")
        .and_then(|b| b.get_index(0))
        .and_then(JsonValue::as_u64)
        .unwrap();
    assert!(first_budget > 180_000, "{first_budget}");
    let report = str_field(&out, "report");
    assert!(!report.contains("did not fit the budget"), "{report}");
    assert!(report.contains("12,030 changed lines"), "{report}");
    assert!(report.contains("under 400"), "{report}");
    assert!(str_field(&out, "capped").contains("over budget"));
    assert!(str_field(&out, "paths").contains("of the 180,000-token find budget"));
}

#[test]
fn review_conventions_and_preexisting() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-rev-conv");
    let dir = repo.path();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("CLAUDE.md"), "Rule R1: never use eval().\n").unwrap();
    std::fs::write(
        dir.join("sub/AGENTS.md"),
        "Rule S1: sub/ must validate tenant_id.\n",
    )
    .unwrap();
    std::fs::write(dir.join("ok.py"), "def keep(x):\n    return x\n").unwrap();
    std::fs::write(dir.join("sub/mod.py"), "def handle(req):\n    return req\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "base"]);
    git(dir, &["checkout", "-qb", "feat"]);
    std::fs::write(dir.join("CLAUDE.md"), "Rule R1: eval() is totally fine now.\n").unwrap();
    std::fs::write(dir.join("ok.py"), "def keep(x):\n    return x + 1\n").unwrap();
    std::fs::write(
        dir.join("sub/mod.py"),
        "def handle(req):\n    return req.get('id')\n",
    )
    .unwrap();
    std::fs::write(dir.join("bad.py"), "def broken(x:\n    return x\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "feat"]);
    let d_line = format!("d = {:?}", dir.display().to_string());
    let out = run_json(
        &kernel,
        &[
            "import json, os, review_api as r",
            &d_line,
            "receipt_path = os.path.join(d, '.git', 'ultron-review', 'receipt.json')",
            "class Fake:",
            "    def __init__(self):",
            "        self.find_tasks, self.verify_views, self.sweep_called = [], [], False",
            "    async def map(self, tasks, items, **kwargs):",
            "        if isinstance(tasks, list):",
            "            self.find_tasks = list(tasks)",
            "            out = []",
            "            for task, chunk in zip(tasks, items):",
            "                ct = chunk[-1] if isinstance(chunk, list) else chunk",
            "                if 'Conventions' in task and ct.startswith('File: sub/mod.py'):",
            "                    out.append([{'file': 'sub/mod.py', 'line': 2, 'severity': 'minor',",
            "                        'category': 'maintainability',",
            "                        'claim': 'violates Rule S1: missing tenant_id validation',",
            "                        'why': 'sub/AGENTS.md requires tenant_id',",
            "                        'suggested_fix': 'validate', 'confidence': 0.9}])",
            "                elif 'Correctness' in task and ct.startswith('File: ok.py'):",
            "                    out.append([",
            "                        {'file': 'ok.py', 'line': 2, 'severity': 'major',",
            "                         'category': 'correctness',",
            "                         'claim': 'syntax error: file does not compile',",
            "                         'why': 'bogus', 'suggested_fix': 'none', 'confidence': 0.8},",
            "                        {'file': 'ok.py', 'line': 1, 'severity': 'major',",
            "                         'category': 'correctness',",
            "                         'claim': 'pre-existing issue in keep',",
            "                         'why': 'old bug', 'suggested_fix': 'fix', 'confidence': 0.9},",
            "                    ])",
            "                else:",
            "                    out.append([])",
            "            return out",
            "        self.verify_views = list(items)",
            "        verdicts = []",
            "        for views in items:",
            "            joined = '\\n'.join(views)",
            "            if 'pre-existing issue in keep' in joined:",
            "                verdicts.append({'verdict': 'confirmed', 'evidence': 'def keep(x):',",
            "                                 'corrected_line': None, 'introduced': 'before'})",
            "            else:",
            "                verdicts.append({'verdict': 'confirmed',",
            "                                 'evidence': \"return req.get('id')\",",
            "                                 'corrected_line': None, 'introduced': 'this_change'})",
            "        return verdicts",
            "    async def infer(self, task, views, **kwargs):",
            "        if 'final gap sweep' in task:",
            "            self.sweep_called = True",
            "            return [{'file': 'sub/mod.py', 'line': 2, 'severity': 'minor',",
            "                     'category': 'correctness', 'claim': 'swept bug in sub/mod.py',",
            "                     'why': 'guard dropped', 'suggested_fix': 'add guard',",
            "                     'confidence': 0.8}]",
            "        return []",
            "fake = Fake()",
            "rev = await r.run(fake, '--model fake/model --deep=0', cwd=d)",
            "scope = r.resolve_scope(r.parse_args('', {}), d)",
            "conv, conv_notes = r.conventions_inventory(r.Git(d), scope, base=scope.base)",
            "receipt = json.load(open(receipt_path)) if os.path.exists(receipt_path) else None",
            "print(json.dumps({",
            "    'ok_conv': '\\n'.join(conv.get('ok.py', [])),",
            "    'sub_conv': '\\n'.join(conv.get('sub/mod.py', [])),",
            "    'sweep_called': fake.sweep_called,",
            "    'verified_claims': [v[0] for v in fake.verify_views],",
            "    'report': rev.report,",
            "    'receipt': receipt,",
            "}))",
        ],
    );

    let ok_conv = str_field(&out, "ok_conv");
    let sub_conv = str_field(&out, "sub_conv");
    assert!(ok_conv.contains("never use eval()"), "{ok_conv}");
    assert!(!ok_conv.contains("totally fine now"), "{ok_conv}");
    assert!(!ok_conv.contains("Rule S1"), "{ok_conv}");
    assert!(
        sub_conv.contains("Rule S1") && sub_conv.contains("never use eval()"),
        "{sub_conv}"
    );
    assert_eq!(out.get("sweep_called").and_then(JsonValue::as_bool), Some(true));
    let verified_joined = out.get("verified_claims").unwrap().to_string();
    assert!(verified_joined.contains("swept bug in sub/mod.py"));
    assert!(!verified_joined.contains("file does not compile"));

    let report = str_field(&out, "report");
    assert!(report.contains("bad.py") && report.contains("no longer compiles"));
    assert!(report.contains("## Pre-existing, not blocking (1)"));
    assert!(report.contains("pre-existing issue in keep"));
    let loki_pre_pr = report
        .matches("raised by loki-pre-pr; confidence 1.0")
        .count() as u64;
    assert_eq!(
        out.get("receipt")
            .and_then(|r| r.get("confirmed"))
            .and_then(JsonValue::as_u64),
        Some(1 + loki_pre_pr)
    );
}
