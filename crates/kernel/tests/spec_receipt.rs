//! `spec_api` tests run in a kernel cell on real temporary git repositories.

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

fn str_field<'a>(value: &'a JsonValue, key: &str) -> &'a str {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| panic!("{key}: {value}"))
}

#[test]
fn spec_builds_or_refuses_description() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-spec-desc");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join("a.py"), "one\n").unwrap();
    git(dir, &["add", "a.py"]);
    git(dir, &["commit", "-qm", "one"]);
    let tree = git(dir, &["rev-parse", "HEAD^{tree}"]);
    let d_line = format!("d = {:?}", dir.display().to_string());
    let code = [
        "import json, os, review_api as r, spec_api as s",
        &d_line,
        "receipt = os.path.join(d, '.git', 'ultron-review', 'receipt.json')",
        "def error(call):",
        "    try:",
        "        return call()",
        "    except r.ReviewError as e:",
        "        return 'error: ' + str(e)",
        "class Ran(str):",
        "    pass",
        "def shell(exit_code):",
        "    async def bash(command, yield_after=None):",
        "        ran = Ran('collected 3 items\\n3 passed in 0.1s\\n\\n')",
        "        ran.exit_code, ran.timed_out = exit_code, False",
        "        return ran",
        "    return bash",
        "def describe():",
        "    return error(lambda: open(s.description(cwd=d)).read())",
        "def reviewed(**fields):",
        "    body = {'tree': r.Git(d).value('rev-parse', 'HEAD^{tree}'), 'confirmed': 0,",
        "            'incomplete': False, 'waived': None, 'files': ['a.py'],",
        "            'purposes': [{'purpose': 'add daily totals', 'files': ['a.py']}]}",
        "    json.dump({**body, **fields}, open(receipt, 'w'))",
        "out = {'unreviewed': describe()}",
        "out['empty'] = error(lambda: s.write('Totals', 'Totals per day.', [' '], cwd=d))",
        "out['early_decision'] = error(lambda: s.decide('UTC days', 'no zone', 'key', cwd=d))",
        "out['written'] = s.write('Totals', 'The page shows totals per day.',",
        "                         ['A day with sales shows their sum',",
        "                          'A day without sales shows 0'], cwd=d)",
        "out['again'] = error(lambda: s.write('Other', 'x', ['y'], cwd=d))",
        "choice = ('Totals are per UTC day', 'the ticket names no time zone',",
        "          'the grouping key becomes the shop time zone')",
        "s.decide(*choice, cwd=d)",
        "out['decided'] = s.decide(*choice, cwd=d)",
        "out['half_decision'] = error(lambda: s.decide('Totals are per UTC day', ' ', 'x', cwd=d))",
        "try:",
        "    await s.check(shell(0), 'pytest -q | tail -5', cwd=d)",
        "except r.ReviewError as e:",
        "    out['piped'] = str(e)",
        "out['quoted_pipe'] = (await s.check(shell(0), \"rg -c 'a|b' a.py\", cwd=d))['exit_code']",
        "out['no_evidence'] = error(lambda: s.mark('A1', 'pass', ' ', cwd=d))",
        "out['unknown'] = error(lambda: s.mark('A9', 'pass', 'x', cwd=d))",
        "s.mark('A1', 'pass', 'pytest -q tests/test_totals.py: 3 passed', cwd=d)",
        "await r.run(rlm, '--model fake/model', cwd=d)",
        "out['clean_receipt'] = json.load(open(receipt))",
        "reviewed()",
        "out['pending'] = describe()",
        "s.mark('A2', 'blocked', 'no browser on this machine', cwd=d)",
        "out['blocked'] = describe()",
        "s.mark('A2', 'pass', 'curl /totals?day=2026-01-01: 0', cwd=d)",
        "out['passed'] = describe()",
        "await s.check(shell(2), \"rg -c 'a|b' a.py\", cwd=d)",
        "out['failing'] = describe()",
        "await s.check(shell(0), \"rg -c 'a|b' a.py\", cwd=d)",
        "reviewed(files=['a.py', 'b.py'], purposes=[",
        "    {'purpose': 'add daily totals', 'files': ['a.py']},",
        "    {'purpose': 'reformat the audit module', 'files': []}])",
        "out['mixed'] = describe()",
        "r.waive('the reformat is one line the totals need', cwd=d)",
        "out['waived'] = describe()",
        "reviewed(confirmed=1)",
        "out['finding'] = describe()",
        "reviewed(lines=1200)",
        "out['large'] = describe()",
        "reviewed(lines=1000)",
        "out['at_most'] = describe()",
        "reviewed()",
        "s.write('Totals', 'The page shows totals per day.',",
        "        ['A day with sales shows their sum', 'Totals are in UTC'],",
        "        cwd=d, revise='the ticket added time zones')",
        "out['revised'] = json.load(open(os.path.join(d, '.git', 'ultron-review', 'spec.json')))",
        "open(os.path.join(d, 'a.py'), 'w').write('two\\n')",
        "out['dirty_check'] = (await s.check(shell(0), 'pytest -q', cwd=d))['dirty']",
        "items = r._acceptance_items(r.Git(d))",
        "out['items'] = items",
        "scope = r.resolve_scope(r.parse_args('', {}), d)",
        "chunks, _ = r.build_chunks(scope.files, scope.read_file)",
        "plan = r.plan_find(chunks, [*r.parse_args('', {}).reviewers,",
        "                            r.acceptance_reviewer(items)], 100000)",
        "out['frames'] = [reviewer.key for reviewer, _ in plan['frames']]",
        "out['task'] = r.finder_task(r.acceptance_reviewer(items))",
        "print(json.dumps(out))",
    ]
    .join("\n");
    let result = kernel.execute(&code, None, None).unwrap();
    assert_eq!(result.status, Status::Ok, "{result:?}");
    let out = ultron_json::parse(result.stdout.trim()).unwrap();

    assert!(str_field(&out, "unreviewed").contains("has not been reviewed"));
    assert!(str_field(&out, "empty").starts_with("error: "));
    let written = str_field(&out, "written");
    assert!(written.contains("A1 A day with sales shows their sum"));
    assert!(written.contains("spec_api.decide("));
    assert!(str_field(&out, "again").contains("revise="));
    assert!(str_field(&out, "early_decision").contains("no spec on this branch"));
    let decided = str_field(&out, "decided");
    assert!(decided.contains("D1 Totals are per UTC day") && !decided.contains("D2"));
    assert!(str_field(&out, "half_decision").starts_with("error: "));
    assert!(str_field(&out, "piped").contains("hides its exit code"));
    assert_eq!(out.get("quoted_pipe").and_then(JsonValue::as_u64), Some(0));
    assert!(str_field(&out, "no_evidence").contains("evidence"));
    assert!(str_field(&out, "unknown").contains("A9"));
    let clean = out.get("clean_receipt").unwrap();
    assert_eq!(clean.get("files"), Some(&json_arr([])));
    assert_eq!(clean.get("purposes"), Some(&json_arr([])));

    assert!(str_field(&out, "pending").contains("A2 is pending"));
    assert!(str_field(&out, "blocked").contains("A2 is blocked"));
    let passed = str_field(&out, "passed");
    assert!(passed.starts_with(&format!("<!-- ultron-description tree={tree} -->\n")));
    assert!(passed.contains("## Why\n\nThe page shows totals per day.\n"));
    assert!(passed.contains("## What changed\n\n- add daily totals (`a.py`)\n"));
    assert!(passed.contains(
        "- pass A1 A day with sales shows their sum: pytest -q tests/test_totals.py: 3 passed\n"
    ));
    assert!(passed.contains(
        "## Verification\n\n- `rg -c 'a|b' a.py`: exit 0 on this tree, \
         last line `3 passed in 0.1s`\n"
    ));
    assert!(passed.contains(
        "## Decisions\n\n- D1 Totals are per UTC day. Why: the ticket names no time zone. \
         If overruled: the grouping key becomes the shop time zone.\n"
    ));
    assert!(!passed.contains("## Scope"));
    assert!(str_field(&out, "failing").contains("exit 2"));

    let mixed = str_field(&out, "mixed");
    assert!(
        mixed.contains("2 separate purposes")
            && mixed.contains("b.py")
            && mixed.contains("review_api.waive")
    );
    let waived = str_field(&out, "waived");
    assert!(waived.contains(
        "## Scope\n\n- Ships with open items (the reformat is one line the totals need):"
    ));
    assert!(waived.contains("2 separate purposes"));
    assert!(str_field(&out, "finding").contains("1 confirmed finding"));
    let large = str_field(&out, "large");
    assert!(large.contains("1,200 changed lines") && large.contains("split it by idea"));
    assert!(!str_field(&out, "at_most").contains("changed lines"));

    let revised = out.get("revised").unwrap();
    assert_eq!(
        revised.get("revisions"),
        Some(&json_arr([JsonValue::from("the ticket added time zones")]))
    );
    assert_eq!(
        revised
            .get("decisions")
            .and_then(|d| d.get_index(0))
            .and_then(|d| d.get("id"))
            .and_then(JsonValue::as_str),
        Some("D1")
    );
    assert_eq!(
        revised
            .get("acceptance")
            .and_then(|a| a.get_index(0))
            .and_then(|a| a.get("status"))
            .and_then(JsonValue::as_str),
        Some("pass")
    );
    assert_eq!(
        revised.get("acceptance").and_then(|a| a.get_index(1)),
        Some(&json_obj([
            ("id", JsonValue::from("A2")),
            ("text", JsonValue::from("Totals are in UTC")),
            ("status", JsonValue::from("pending")),
            ("evidence", JsonValue::from("")),
        ]))
    );
    assert_eq!(out.get("dirty_check").and_then(JsonValue::as_bool), Some(true));
    assert_eq!(
        out.get("items"),
        Some(&json_arr([
            JsonValue::from("A1 (pass): A day with sales shows their sum"),
            JsonValue::from("A2 (pending): Totals are in UTC"),
        ]))
    );
    let frames = out.get("frames").unwrap().as_array().unwrap();
    assert_eq!(frames.last().and_then(JsonValue::as_str), Some("acceptance"));
    assert!(str_field(&out, "task").contains("A2 (pending): Totals are in UTC"));
}

#[test]
fn each_stack_branch_keeps_own_spec() {
    let kernel = new_kernel();
    let repo = TempDir::new("kernel-spec-stack");
    let dir = repo.path();
    git(dir, &["init", "-q"]);
    std::fs::write(dir.join("a.py"), "one\n").unwrap();
    git(dir, &["add", "a.py"]);
    git(dir, &["commit", "-qm", "one"]);
    git(dir, &["checkout", "-q", "-b", "stack/schema"]);
    let d_line = format!("d = {:?}", dir.display().to_string());
    let code = [
        "import json, subprocess, review_api as r, spec_api as s",
        &d_line,
        "def checkout(*args):",
        "    subprocess.run(['git', 'checkout', '-q', *args], cwd=d, check=True)",
        "s.write('Schema', 'The table exists.', ['The migration adds the table'], cwd=d)",
        "s.mark('A1', 'pass', 'migrate: ok', cwd=d)",
        "checkout('-b', 'stack/emitter')",
        "out = {'child_before': s.read(cwd=d)}",
        "s.write('Emitter', 'Rows are written.', ['A sale writes a row'], cwd=d)",
        "out['child'] = s.read(cwd=d)",
        "checkout('stack/schema')",
        "out['parent'] = s.read(cwd=d)",
        "out['parent_items'] = r._acceptance_items(r.Git(d))",
        "checkout('stack/emitter')",
        "out['child_again'] = s.read(cwd=d)",
        "print(json.dumps(out))",
    ]
    .join("\n");
    let result = kernel.execute(&code, None, None).unwrap();
    assert_eq!(result.status, Status::Ok, "{result:?}");
    let out = ultron_json::parse(result.stdout.trim()).unwrap();

    assert!(str_field(&out, "child_before").contains("No spec on this branch"));
    assert!(str_field(&out, "child").contains("Spec: Emitter"));
    let parent = str_field(&out, "parent");
    assert!(parent.contains("Spec: Schema") && parent.contains("pass A1"));
    assert_eq!(
        out.get("parent_items"),
        Some(&json_arr([JsonValue::from(
            "A1 (pass): The migration adds the table"
        )]))
    );
    assert!(str_field(&out, "child_again").contains("Spec: Emitter"));
}
