//! Integration tests for STITCH++ diff-proving (checked-in and ephemeral Python harnesses).

use crate::common::JsonIndexExt;
use crate::static_stage::{engine, git};
use std::path::Path;

type RepoFixture = (crate::common::TempDir, String, String);

fn write_and_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (rel, content) in files {
        let full = repo.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(full, content).expect("write");
    }
    git(repo, &["add", "."]);
    git(repo, &["commit", "-qm", message]);
    git(repo, &["rev-parse", "HEAD"])
}

fn commit_repo(base_files: &[(&str, &str)], head_files: &[(&str, &str)]) -> RepoFixture {
    let dir = crate::common::tempdir().expect("dir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let base = write_and_commit(dir.path(), base_files, "base");
    let head = write_and_commit(dir.path(), head_files, "head");
    (dir, base, head)
}

fn stitch_script(setup: &str, exec_lines: &[&str], output_expr: &str) -> String {
    let indented = exec_lines
        .iter()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let parts = [
        "import os",
        setup,
        "scope, git, _ = a._scope({'repoDir': repo, 'base': base, 'head': head}, None)",
        "def fake_which(name):",
        "    return {'docker': '/fake/docker', 'uvx': '/fake/uvx'}.get(name)",
        "def fake_exec(argv, cwd, env, timeout):",
        &indented,
        "out = asyncio.run(st.run_static(",
        "    object(), scope.files, scope.read_file, a._rev_reader(git, base),",
        "    which=fake_which, executor=fake_exec, repo_root=repo, base_rev=base,",
        "))",
        "stage = next(s for s in out['stages'] if s['name'] == 'stitch')",
        "found = [f for f in out['findings'] if f.get('source') == 'static:stitch']",
        &format!("print(json.dumps({output_expr}))"),
    ];
    parts.join("\n")
}

fn crash_exec_lines(new_msg: &str, old_msg: &str, record_build: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if record_build {
        lines.push("if 'build' in argv:".into());
        lines.push("    seen['cwd'] = cwd".into());
        lines.push("    seen['toml'] = open(os.path.join(cwd, 'stitch.toml')).read()".into());
        lines.push("    hpath = os.path.join(cwd, 'harness', 'diff_targets.py')".into());
        lines.push("    seen['harness'] = open(hpath).read()".into());
    }
    let first = format!("{{'id': 'c1', 'message': {new_msg:?}}}");
    let second = format!("{{'id': 'c2', 'message': {old_msg:?}}}");
    lines.push("if 'crashes' in argv:".into());
    lines.push(format!("    return 0, json.dumps([{first}, {second}])"));
    lines.push("if 'exec' in argv and 'c1' in argv: return 0, 'no crash'".into());
    lines.push("if 'exec' in argv and 'c2' in argv: return 1, 'crash: boom'".into());
    lines.push("return 0, 'ok'".into());
    lines
}

#[test]
fn checked_in_stitch_proves_regression() {
    let toml = concat!(
        "[project]\nname = \"demo\"\nlanguage = \"rust\"\nstitch_version = \"0.2.0\"\n\n",
        "[rust.dependencies]\ndemo = { path = \"/src/crates/demo\" }\n",
    );
    let (dir, base, head) = commit_repo(
        &[
            ("crates/demo/src/lib.rs", "pub fn parse(s: &str) -> usize { s.len() }\n"),
            ("stitch/demo/stitch.toml", toml),
        ],
        &[(
            "crates/demo/src/lib.rs",
            "pub fn parse(s: &str) -> usize {\n    s.as_bytes()[0] as usize\n}\n",
        )],
    );

    let exec_owned = crash_exec_lines(
        "panic in crates/demo/src/lib.rs:2 index out of bounds",
        "pre-existing panic in crates/demo/src/lib.rs",
        false,
    );
    let exec_refs: Vec<&str> = exec_owned.iter().map(String::as_str).collect();
    let out_expr = concat!(
        "{'status': stage['status'], ",
        "'findings': [[f['file'], f['line'], f['severity'], f['host_confirmed']] for f in found]}",
    );
    let body = stitch_script("", &exec_refs, out_expr);

    let got = engine(dir.path(), &base, &head, &body);
    assert_eq!(got.k("status"), json!("findings"), "{got}");
    assert_eq!(got.k("findings").as_array().map(Vec::len), Some(1), "{got}");
    assert_eq!(got.k("findings").i(0).i(0), json!("crates/demo/src/lib.rs"), "{got}");
    assert_eq!(got.k("findings").i(0).i(2), json!("blocker"), "{got}");
    assert_eq!(got.k("findings").i(0).i(3), json!(true), "{got}");
}

#[test]
fn ephemeral_python_proves_regression() {
    let eph_root = crate::common::tempdir().expect("ephemeral");
    let (dir, base, head) = commit_repo(
        &[
            ("pkg/__init__.py", ""),
            (
                "pkg/parse.py",
                "def parse_header(line: str, limit: int) -> str:\n    return line[:limit]\n",
            ),
        ],
        &[(
            "pkg/parse.py",
            "def parse_header(line: str, limit: int) -> str:\n    return line.split(':')[1][:limit]\n",
        )],
    );

    let eph_path = eph_root.path().to_string_lossy().to_string();
    let setup = format!("os.environ['ULTRON_STITCH_DIR'] = {eph_path:?}\nseen = {{}}");
    let exec_owned = crash_exec_lines(
        "IndexError in pkg/parse.py:2",
        "pre-existing error in pkg/parse.py",
        true,
    );
    let exec_refs: Vec<&str> = exec_owned.iter().map(String::as_str).collect();
    let out_expr = format!(
        "{{\
            'status': stage['status'], \
            'findings': [[f['file'], f['line'], f['severity'], f['host_confirmed']] for f in found], \
            'cwd_in_eph': seen.get('cwd', '').startswith({eph_path:?}), \
            'harness_ok': 'parse_header' in seen.get('harness', ''), \
            'toml_ok': 'include = [\"pkg\"]' in seen.get('toml', ''), \
            'repo_untouched': not os.path.exists(os.path.join(repo, 'stitch'))\
        }}"
    );
    let body = stitch_script(&setup, &exec_refs, &out_expr);

    let got = engine(dir.path(), &base, &head, &body);
    assert_eq!(got.k("status"), json!("findings"), "{got}");
    assert_eq!(got.k("findings").as_array().map(Vec::len), Some(1), "{got}");
    assert_eq!(got.k("findings").i(0).i(0), json!("pkg/parse.py"), "{got}");
    assert_eq!(got.k("cwd_in_eph"), json!(true), "{got}");
    assert_eq!(got.k("harness_ok"), json!(true), "{got}");
    assert_eq!(got.k("toml_ok"), json!(true), "{got}");
    assert_eq!(got.k("repo_untouched"), json!(true), "{got}");
}

#[test]
fn ephemeral_missing_deps_skips() {
    let eph_root = crate::common::tempdir().expect("ephemeral");
    let (dir, base, head) = commit_repo(
        &[("pkg/mod.py", "def f(x: str) -> str:\n    return x\n")],
        &[(
            "pkg/mod.py",
            "import nonexistent_dep\ndef f(x: str) -> str:\n    return x.strip()\n",
        )],
    );

    let eph_path = eph_root.path().to_string_lossy().to_string();
    let setup = format!("os.environ['ULTRON_STITCH_DIR'] = {eph_path:?}\nseen_cwd = []");
    let exec_lines = [
        "seen_cwd.append(cwd)",
        "if 'check' in argv: return 1, \"ModuleNotFoundError: No module named 'nonexistent_dep'\"",
        "return 0, 'ok'",
    ];
    let out_expr = concat!(
        "{'status': stage['status'], ",
        "'cleaned_up': bool(seen_cwd) and not os.path.exists(seen_cwd[0])}",
    );
    let body = stitch_script(&setup, &exec_lines, out_expr);

    let got = engine(dir.path(), &base, &head, &body);
    assert_eq!(got.k("status"), json!("skipped"), "{got}");
    assert_eq!(got.k("cleaned_up"), json!(true), "{got}");
}
