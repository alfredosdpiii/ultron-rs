//! The model's `bash` result conventions (`host::bash_notes`), through `runtime.py` under the Rust kernel.

use crate::common::{field, json_obj, runtime_path, tempdir};
use host::bash_notes::{annotate, exit_note};
use host::{AllowAll, Host};
use kernel::{Kernel, KernelOptions, Status};
use std::sync::Arc;
use ultron_json::JsonValue;

#[test]
fn exit_note_simple_pipelines() {
    let noted = [
        ("grep nomatch f.txt", "No matches found"),
        ("egrep 'a|b' f.txt", "No matches found"),
        ("fgrep x f.txt", "No matches found"),
        ("rg -n pattern src", "No matches found"),
        ("cat f.txt | sort | grep -c x", "No matches found"),
        ("cat f.txt |& grep x", "No matches found"),
        ("LC_ALL=C grep x f.txt", "No matches found"),
        ("/usr/bin/grep x f.txt", "No matches found"),
        ("grep x f.txt 2>&1", "No matches found"),
        ("grep x f.txt &>/dev/null", "No matches found"),
        ("grep 'a;b && c' f.txt", "No matches found"),
        ("grep \"x|y\" f.txt", "No matches found"),
        ("grep a#b f.txt", "No matches found"),
        ("diff -u a b", "Files differ"),
        ("cmp a b", "Files differ"),
        ("test -f missing", "Condition is false"),
        ("[ -e missing ]", "Condition is false"),
    ];
    for (command, note) in noted {
        assert_eq!(exit_note(command, Some(1)), Some(note), "{command}");
        assert_eq!(exit_note(command, Some(2)), None, "{command}: only exit code 1");
        assert_eq!(exit_note(command, Some(0)), None, "{command}");
        assert_eq!(exit_note(command, None), None, "{command}");
    }

    let plain = [
        "grep x f.txt; echo done",
        "cd sub && grep x f.txt",
        "false || grep x f.txt",
        "grep x f.txt &",
        "echo a\ngrep x f.txt",
        "grep x f.txt\nfalse",
        "(grep x f.txt)",
        "{ grep x f.txt; }",
        "grep x $(ls)",
        "grep x `ls`",
        "grep x \"$(ls)\"",
        "echo x # | grep y",
        "! grep x f.txt",
        "grep x f.txt | head -1",
        "find . -name missing",
        "ls missing",
        "xargs grep x",
        "grep 'x f.txt",
        "grep x |",
        "",
    ];
    for command in plain {
        assert_eq!(exit_note(command, Some(1)), None, "{command:?}");
    }
}

#[test]
fn annotate_skips_unfinished() {
    let mut finished = json_obj([
        ("output", JsonValue::from("")),
        ("exit_code", JsonValue::from(1)),
        ("cancelled", JsonValue::from(false)),
        ("timed_out", JsonValue::from(false)),
    ]);
    annotate(&mut finished, "grep x f", None);
    assert_eq!(field(&finished, "exit_note").as_str(), Some("No matches found"));

    for unfinished in [
        json_obj([
            ("output", JsonValue::from("")),
            ("exit_code", JsonValue::from(1)),
            ("running", JsonValue::from(true)),
        ]),
        json_obj([
            ("output", JsonValue::from("")),
            ("exit_code", JsonValue::from(1)),
            ("cancelled", JsonValue::from(true)),
        ]),
        json_obj([
            ("output", JsonValue::from("")),
            ("exit_code", JsonValue::from(1)),
            ("timed_out", JsonValue::from(true)),
        ]),
        json_obj([
            ("text", JsonValue::from("")),
            ("exit_code", JsonValue::from(1)),
            ("status", JsonValue::from("failed")),
        ]),
    ] {
        let mut result = unfinished.clone();
        annotate(&mut result, "grep x f", None);
        assert_eq!(result, unfinished);
    }

    let mut unsandboxed = json_obj([
        ("output", JsonValue::from("bash: connect: Network is unreachable")),
        ("exit_code", JsonValue::from(1)),
    ]);
    annotate(&mut unsandboxed, "exec 3<>/dev/tcp/192.0.2.1/80", None);
    assert!(unsandboxed.get("sandbox_note").is_none(), "{unsandboxed}");
}

fn run_ok(kernel: &Kernel, code: &str) -> String {
    let result = kernel
        .execute(code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"));
    assert_eq!(result.status, Status::Ok, "{code}: {result:?}");
    result.result.unwrap_or_default()
}

#[test]
fn no_match_reads_as_result() {
    let dir = tempdir();
    let cwd = dir.path().canonicalize().unwrap();
    std::fs::write(cwd.join("f.txt"), "alpha\nbeta\n").unwrap();
    std::fs::write(cwd.join("a"), "one\n").unwrap();
    std::fs::write(cwd.join("b"), "two\n").unwrap();

    for yield_after in ["", "off"] {
        let host = Arc::new(Host::new(&cwd, cwd.join(".jobs"), &cwd, Box::new(AllowAll)));
        let mut options = KernelOptions::new(&cwd, runtime_path());
        options
            .env
            .push((kernel::env::BASH_YIELD_AFTER_ENV.into(), yield_after.into()));
        let kernel = Kernel::new(options, host).unwrap();
        let cases = [
            (
                "r = await bash('''grep nomatch f.txt''')\n(str(r), r.exit_code, r.ok, r.exit_note)",
                "('[No matches found (exit code 1)]', 1, False, 'No matches found')",
            ),
            (
                "str(await bash('''cat f.txt | grep -c nomatch'''))",
                "'0\\n[No matches found (exit code 1)]'",
            ),
            (
                "str(await bash('''diff a b'''))",
                "'1c1\\n< one\\n---\\n> two\\n[Files differ (exit code 1)]'",
            ),
            (
                "str(await bash('''[ -e missing ]'''))",
                "'[Condition is false (exit code 1)]'",
            ),
            (
                "r = await bash('''grep alpha f.txt''')\n(str(r), r.ok, r.exit_note)",
                "('alpha', True, None)",
            ),
            (
                "r = await bash('''grep nomatch f.txt && echo found''')\n(str(r), r.exit_note)",
                "('[exit code 1]', None)",
            ),
            (
                "str(await bash('''grep x missing.txt'''))",
                "'grep: missing.txt: No such file or directory\\n[exit code 2]'",
            ),
            (
                "str(await bash('''ls missing.txt 2>/dev/null'''))",
                "'[exit code 2]'",
            ),
        ];
        for (code, want) in cases {
            assert_eq!(run_ok(&kernel, code), want, "yield_after={yield_after:?} {code}");
        }

        let job_code = concat!(
            "j = await bash('''grep nomatch f.txt''', yield_after=120)\n",
            "await j.result()\n",
            "(j.exit_code, j.ok, j.exit_note, str(j).startswith('[job '), ",
            "' No matches found (exit code 1) after ' in str(j))"
        );
        let job = run_ok(&kernel, job_code);
        assert_eq!(
            job, "(1, False, 'No matches found', True, True)",
            "yield_after={yield_after:?}"
        );

        let failed_code = concat!(
            "j = await bash('''grep x missing.txt''', yield_after=120)\n",
            "await j.result()\n",
            "(j.exit_note, ' exit code 2 after ' in str(j))"
        );
        let failed_job = run_ok(&kernel, failed_code);
        assert_eq!(failed_job, "(None, True)");
        kernel.shutdown();
    }
}
