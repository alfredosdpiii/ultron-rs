//! REPL polish tests: AST host-binding protection, `console` buffer, and sticky file hooks.

use std::path::Path;
use std::sync::Arc;

use kernel::{ExecutionResult, HostHandler, Kernel, Signal, Status};
use ultron_json::{JsonMap, JsonValue};

use crate::common::{TempDir, json_arr, json_obj, runtime_path, test_options};

fn kernel_in(cwd: &Path, handler: Arc<dyn HostHandler>) -> Kernel {
    Kernel::new(test_options(cwd, runtime_path()), handler).expect("kernel options")
}

fn null_handler() -> Arc<dyn HostHandler> {
    Arc::new(|_: &str, _: JsonMap, _: &Signal| Ok(JsonValue::Null))
}

fn run(kernel: &Kernel, code: &str) -> ExecutionResult {
    kernel
        .execute(code, None, None)
        .unwrap_or_else(|error| panic!("{code}: {error}"))
}

#[test]
fn ast_preflight_blocks_host_overwrites() {
    let dir = TempDir::new("kernel-repl-ast");
    let kernel = kernel_in(dir.path(), null_handler());

    let blocked = [
        "side_effect = 1\nrlm = 123",
        "del ctx",
        "def rlm(): pass",
        "async def ctx(): pass",
        "class rlm: pass",
        "import math as ctx",
        "from math import sin as rlm",
        "for ctx in [1]: pass",
        "with open('/dev/null') as rlm: pass",
        "try:\n    1/0\nexcept ZeroDivisionError as ctx:\n    pass",
        "[x for x in [1] if (rlm := x)]",
        "def sneak():\n    global ctx\n    ctx = lambda *a: None",
    ];

    for code in blocked {
        let res = run(&kernel, code);
        assert_eq!(res.status, Status::Error, "{code}: expected ReplGlobalOverwrite");
        let err = res.error.as_ref().unwrap();
        assert_eq!(err.ename, "ReplGlobalOverwrite", "{code}: {err:?}");
        assert!(
            err.evalue.contains("cannot overwrite protected host binding"),
            "{code}: {err:?}"
        );
    }

    let check = run(&kernel, "'side_effect' in globals() and hasattr(rlm, 'infer')");
    assert_eq!(check.status, Status::Ok);
    assert_eq!(check.result.as_deref(), Some("False"));

    let allowed = run(
        &kernel,
        concat!(
            "import os, json, re, asyncio\n",
            "from pathlib import Path\n",
            "tools = ['ok']\n",
            "def f(read, edit=1):\n",
            "    bash = read + edit\n",
            "    return bash\n",
            "class C:\n",
            "    def write(self): return 7\n",
            "vals = [bash for bash in range(3)]\n",
            "(f(2), C().write(), vals, tools[0])"
        ),
    );
    assert_eq!(allowed.status, Status::Ok, "{allowed:?}");
    assert_eq!(allowed.result.as_deref(), Some("(3, 7, [0, 1, 2], 'ok')"));
}

#[test]
fn console_buffer_separates_quiet_logs() {
    let dir = TempDir::new("kernel-repl-console");
    let kernel = kernel_in(dir.path(), null_handler());

    let c1 = run(
        &kernel,
        "print('line-1')\nprint('err-1', file=__import__('sys').stderr)",
    );
    assert_eq!(c1.status, Status::Ok);
    assert_eq!(c1.stdout, "line-1\n");
    assert_eq!(c1.stderr, "err-1\n");

    let c2 = run(
        &kernel,
        concat!(
            "console.log('quiet-log-1')\n",
            "with console.capture():\n",
            "    print('captured-out-1')\n",
            "    print('captured-err-1', file=__import__('sys').stderr)\n",
            "{'ok': True}"
        ),
    );
    assert_eq!(c2.status, Status::Ok, "{c2:?}");
    assert_eq!(c2.stdout, "");
    assert_eq!(c2.stderr, "");
    assert_eq!(c2.result.as_deref(), Some("{'ok': True}"));

    let c3 = run(
        &kernel,
        concat!(
            "print(json.dumps({\n",
            "    'all_tail': console.tail(3),\n",
            "    'log_tail': console.tail(5, stream='log'),\n",
            "    'err_tail': console.tail(5, stream='stderr'),\n",
            "    'out_head': console.head(2, stream='stdout'),\n",
            "    'search': console.search(r'captured-.*-1'),\n",
            "    'preview_lines': console.preview(max_bytes=128)['lines'],\n",
            "}))"
        ),
    );
    assert_eq!(c3.status, Status::Ok, "{c3:?}");
    let parsed = ultron_json::parse(c3.stdout.trim()).unwrap();
    assert_eq!(
        parsed.get("all_tail").and_then(JsonValue::as_str),
        Some("quiet-log-1\ncaptured-out-1\ncaptured-err-1")
    );
    assert_eq!(
        parsed.get("log_tail").and_then(JsonValue::as_str),
        Some("quiet-log-1")
    );
    assert_eq!(
        parsed.get("err_tail").and_then(JsonValue::as_str),
        Some("err-1\ncaptured-err-1")
    );
    assert_eq!(
        parsed.get("out_head").and_then(JsonValue::as_str),
        Some("line-1\ncaptured-out-1")
    );
    assert_eq!(
        parsed.get("search"),
        Some(&json_arr([
            JsonValue::from("captured-out-1"),
            JsonValue::from("captured-err-1"),
        ]))
    );
    assert_eq!(parsed.get("preview_lines").and_then(JsonValue::as_u64), Some(5));

    let c5 = run(
        &kernel,
        concat!(
            "console.clear()\n",
            "for i in range(4200):\n",
            "    console.log(f'row-{i}')\n",
            "print(json.dumps({'stats': console.stats(), 'tail': console.tail(2)}))"
        ),
    );
    assert_eq!(c5.status, Status::Ok, "{c5:?}");
    let bounded = ultron_json::parse(c5.stdout.trim()).unwrap();
    let dropped = bounded
        .get("stats")
        .and_then(|s| s.get("dropped_lines"))
        .and_then(JsonValue::as_u64)
        .unwrap();
    assert!(dropped >= 200);
    assert_eq!(
        bounded.get("tail").and_then(JsonValue::as_str),
        Some("row-4198\nrow-4199")
    );
}

#[test]
fn file_hooks_stay_sticky_fail_closed() {
    let dir = TempDir::new("kernel-repl-hooks");
    let handler: Arc<dyn HostHandler> =
        Arc::new(|kind: &str, payload: JsonMap, _: &Signal| {
            if kind != "files.before_write" {
                return Err(format!("unexpected {kind}"));
            }
            let content = payload
                .get("writes")
                .and_then(|w| w.get_index(0))
                .and_then(|w| w.get("content"))
                .and_then(JsonValue::as_str)
                .unwrap_or("");
            if content == "TRIGGER_HOST_ERR" {
                return Err("policy service unavailable".into());
            }
            Ok(json_obj([(
                "results",
                json_arr([json_obj([
                    ("blocked", JsonValue::from(content == "BLOCKED")),
                    ("reason", JsonValue::from("host denied")),
                ])]),
            )]))
        });
    let mut opts = test_options(dir.path(), runtime_path());
    opts.env.push(("ULTRON_FILE_HOOKS".into(), "1".into()));
    let kernel = Kernel::new(opts, handler).expect("kernel options");

    let bypass = run(
        &kernel,
        "os.environ['ULTRON_FILE_HOOKS'] = '0'\nawait write('secret.txt', 'BLOCKED')",
    );
    assert_eq!(bypass.status, Status::Error, "{bypass:?}");
    let err = bypass.error.unwrap();
    assert_eq!(err.ename, "ValueError");
    assert!(err.evalue.contains("host denied"), "{err:?}");
    assert!(!dir.path().join("secret.txt").exists());

    let fail_closed = run(&kernel, "await write('fail.txt', 'TRIGGER_HOST_ERR')");
    assert_eq!(fail_closed.status, Status::Error, "{fail_closed:?}");
    let err = fail_closed.error.unwrap();
    assert_eq!(err.ename, "ValueError");
    assert!(err.evalue.contains("write hook check failed"), "{err:?}");
    assert!(!dir.path().join("fail.txt").exists());

    let ok = run(&kernel, "await write('ok.txt', 'hello')");
    assert_eq!(ok.status, Status::Ok, "{ok:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ok.txt")).unwrap(),
        "hello"
    );
}
