//! Replays crates/host/fixtures/host.json from the TypeScript host operations serving `runtime.py`.

use crate::common::{field, json_arr, json_obj, parse_json, runtime_path, tempdir};
use host::{AllowAll, Guard, Host};
use kernel::{Kernel, KernelOptions};
use std::path::Path;
use std::sync::Arc;
use ultron_json::{JsonEncode, JsonValue};

fn normalize(text: &str, cwd: &str, jobs: &str) -> String {
    let text = text.replace(jobs, "<jobs>").replace(cwd, "<cwd>");
    replace_ids(
        &replace_ids(&text, "job-", 8, "job-ID"),
        "pi-bash-",
        16,
        "pi-bash-ID",
    )
}

fn replace_ids(text: &str, prefix: &str, len: usize, id: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(prefix) {
        out.push_str(&rest[..at]);
        let tail = &rest[at + prefix.len()..];
        let hex = tail
            .bytes()
            .take(len)
            .filter(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
            .count();
        if hex == len {
            out.push_str(id);
            rest = &tail[len..];
        } else {
            out.push_str(prefix);
            rest = tail;
        }
    }
    out + rest
}

fn exec_recorded(kernel: &Kernel, code: &str, cwd: &str, jobs: &str) -> JsonValue {
    match kernel.execute(code, None, None) {
        Ok(result) => {
            let error = result
                .error
                .map(|err| JsonValue::from(format!("{}: {}", err.ename, err.evalue)))
                .unwrap_or(JsonValue::Null);
            let recorded = json_obj([
                ("status", result.status.to_json()),
                ("stdout", JsonValue::from(result.stdout)),
                ("result", result.result.map_or(JsonValue::Null, JsonValue::from)),
                ("error", error),
            ]);
            let normalized = parse_json(&normalize(&recorded.to_string(), cwd, jobs));
            json_obj([("code", JsonValue::from(code)), ("ok", normalized)])
        }
        Err(error) => json_obj([
            ("code", JsonValue::from(code)),
            ("error", JsonValue::from(normalize(error.message(), cwd, jobs))),
        ]),
    }
}

fn replay(cells: &[String], guard: Box<dyn Guard>) -> Vec<JsonValue> {
    let dir = tempdir();
    let cwd = dir.path().canonicalize().unwrap();
    let jobs = cwd.join(".jobs");
    let host = Arc::new(Host::new(&cwd, &jobs, &cwd, guard));
    let mut options = KernelOptions::new(&cwd, runtime_path());
    options
        .env
        .push((kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()));
    options
        .env
        .push(("ULTRON_TMPDIR".into(), cwd.to_string_lossy().into_owned()));
    let kernel = Kernel::new(options, host).unwrap();
    let cwd_text = cwd.to_string_lossy().into_owned();
    let jobs_text = jobs.to_string_lossy().into_owned();

    let results = cells
        .iter()
        .map(|code| exec_recorded(&kernel, code, &cwd_text, &jobs_text))
        .collect();
    kernel.shutdown();
    results
}

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/host.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

#[test]
fn host_cells_match_the_typescript_host() {
    let data = fixture();
    let expected = field(&data, "results").as_array().unwrap();
    let cells: Vec<String> = expected
        .iter()
        .map(|rec| field(rec, "code").as_str().unwrap().to_owned())
        .collect();
    let actual = replay(&cells, Box::new(AllowAll));
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual, expected);
    }
    assert_eq!(actual.len(), expected.len());
}

#[test]
fn chunk_cleaning_matches_ts() {
    for case in field(&fixture(), "clean").as_array().unwrap() {
        let input = field(case, "input").as_str().unwrap();
        assert_eq!(
            host::text::clean(input),
            field(case, "output").as_str().unwrap(),
            "{input:?}"
        );
    }
}

#[test]
fn host_truncate_tail_matches_typescript() {
    for case in field(&fixture(), "tail").as_array().unwrap() {
        let input = field(case, "input").as_str().unwrap();
        let output = host::text::truncate_tail(input);
        assert_eq!(
            output.is_some(),
            field(case, "truncated").as_bool().unwrap(),
            "{}",
            input.len()
        );
        assert_eq!(
            output.as_deref().unwrap_or(input),
            field(case, "output").as_str().unwrap(),
            "{}",
            input.len()
        );
    }
}

#[test]
fn streaming_decoder_matches_ts() {
    for case in field(&fixture(), "decoder").as_array().unwrap() {
        let bytes: Vec<u8> = field(case, "bytes")
            .as_array()
            .unwrap()
            .iter()
            .map(|byte| byte.as_u64().unwrap() as u8)
            .collect();
        let cut = field(case, "cut").as_u64().unwrap() as usize;
        let mut decoder = host::text::Decoder::default();
        let text = decoder.decode(&bytes[..cut], true)
            + &decoder.decode(&bytes[cut..], true)
            + &decoder.decode(&[], false);
        assert_eq!(text, field(case, "text").as_str().unwrap(), "{bytes:?} cut {cut}");
    }
}

struct Strict;

impl Guard for Strict {
    fn before_shell(&self, _lane: &str, command: &str) -> Option<String> {
        command.starts_with("rm ").then(|| "loki: no rm".to_owned())
    }
    fn before_write(&self, _lane: &str, _path: &str, content: &str) -> JsonValue {
        json_obj([
            ("blocked", JsonValue::from(content.contains("FORBIDDEN"))),
            ("reason", JsonValue::from("loki: forbidden word")),
            ("notes", json_arr([JsonValue::from("[loki] checked")])),
        ])
    }
    fn guard_stats(&self) -> Vec<JsonValue> {
        AllowAll.guard_stats()
    }
    fn begin_turn(&self) {}
    fn cell_started(&self, _lane: &str) {}
    fn cell_ended(&self, _lane: &str) {}
    fn take_pending(&self, _lane: &str) -> Option<String> {
        None
    }
    fn settled(&self) {}
    fn is_checking(&self) -> bool {
        false
    }
}

#[test]
fn guard_blocks_writes_and_shell() {
    let cells: Vec<String> = [
        "import os; os.environ['ULTRON_FILE_HOOKS'] = '1'; await write('a.txt', 'fine')",
        "await write('b.txt', 'FORBIDDEN')",
        "os.path.exists('b.txt')",
        "await edit('a.txt', 'fine', 'FORBIDDEN')",
        "open('a.txt').read()",
        "await bash('rm a.txt')",
        "str(await bash('echo ok'))",
    ]
    .map(String::from)
    .to_vec();
    let results = replay(&cells, Box::new(Strict));
    let ok = |idx: usize| {
        let inner = field(&results[idx], "ok");
        (
            field(inner, "stdout").clone(),
            field(inner, "result").clone(),
            field(inner, "error").clone(),
        )
    };
    assert_eq!(
        ok(0),
        (
            JsonValue::from("[loki] checked\n"),
            JsonValue::from("'Wrote a.txt (4 bytes)'"),
            JsonValue::Null
        )
    );
    assert_eq!(
        ok(1),
        (
            JsonValue::from("[loki] checked\n"),
            JsonValue::Null,
            JsonValue::from("ValueError: b.txt was not written: loki: forbidden word")
        )
    );
    assert_eq!(ok(2).1, JsonValue::from("False"));
    assert_eq!(
        ok(3).2,
        JsonValue::from("ValueError: a.txt was not written: loki: forbidden word")
    );
    assert_eq!(ok(4).1, JsonValue::from("'fine'"));
    assert_eq!(
        ok(5).2,
        JsonValue::from("RuntimeError: bash command was not run: loki: no rm")
    );
    assert_eq!(ok(6).1, JsonValue::from("'ok'"));
}

struct Interloper;

impl Guard for Interloper {
    fn before_shell(&self, _lane: &str, _command: &str) -> Option<String> {
        None
    }
    fn before_write(&self, _lane: &str, path: &str, content: &str) -> JsonValue {
        if content.contains("MINE") {
            std::fs::write(path, "theirs\n").unwrap();
        }
        json_obj([("blocked", JsonValue::from(false))])
    }
    fn guard_stats(&self) -> Vec<JsonValue> {
        AllowAll.guard_stats()
    }
    fn begin_turn(&self) {}
    fn cell_started(&self, _lane: &str) {}
    fn cell_ended(&self, _lane: &str) {}
    fn take_pending(&self, _lane: &str) -> Option<String> {
        None
    }
    fn settled(&self) {}
    fn is_checking(&self) -> bool {
        false
    }
}

#[test]
fn gathered_edits_all_land() {
    let gather_cell = concat!(
        "await asyncio.gather(edit('a.txt', 'alpha', 'ALPHA'), ",
        "edit('a.txt', 'beta', 'BETA'), edit('a.txt', 'gamma', 'GAMMA'))"
    );
    let setup_cell = concat!(
        "import os; os.environ['ULTRON_FILE_HOOKS'] = '1'; ",
        "await write('a.txt', 'alpha\\nbeta\\ngamma\\n')"
    );
    let cells: Vec<String> = [setup_cell, gather_cell, "open('a.txt').read()"]
        .map(String::from)
        .to_vec();
    let results = replay(&cells, Box::new(AllowAll));
    assert_eq!(*field(field(&results[1], "ok"), "error"), JsonValue::Null, "{}", results[1]);
    assert_eq!(
        field(field(&results[2], "ok"), "result").as_str(),
        Some("'ALPHA\\nBETA\\nGAMMA\\n'")
    );
}

#[test]
fn edit_refuses_concurrent_change() {
    let cells: Vec<String> = [
        "import os; os.environ['ULTRON_FILE_HOOKS'] = '1'; await write('a.txt', 'one\\n')",
        "await edit('a.txt', 'one', 'MINE')",
        "open('a.txt').read()",
        "await edit('a.txt', 'theirs', 'ours')",
        "open('a.txt').read()",
    ]
    .map(String::from)
    .to_vec();
    let results = replay(&cells, Box::new(Interloper));
    let expected_err = concat!(
        "ValueError: a.txt was not edited: ",
        "it changed on disk while the edit was being checked. Read it again and redo the edit."
    );
    assert_eq!(
        field(field(&results[1], "ok"), "error").as_str(),
        Some(expected_err)
    );
    assert_eq!(field(field(&results[2], "ok"), "result").as_str(), Some("'theirs\\n'"));
    assert_eq!(field(field(&results[3], "ok"), "result").as_str(), Some("'Edited a.txt'"));
    assert_eq!(field(field(&results[4], "ok"), "result").as_str(), Some("'ours\\n'"));
}

#[test]
fn refuses_model_or_agent_requests() {
    let kinds = [
        "rlm.infer",
        "rlm.map",
        "rlm.spawn",
        "agents.invoke",
        "memory.prepare",
        "rlm.view_image",
        "rlm.load",
    ];
    let cells: Vec<String> = kinds
        .iter()
        .map(|kind| format!("await rlm.host_request('{kind}', {{}})"))
        .collect();
    for (kind, result) in kinds.iter().zip(replay(&cells, Box::new(AllowAll))) {
        let expected = format!(
            "RuntimeError: Ultron RLM host request is not available in this host yet: {kind}"
        );
        assert_eq!(
            field(field(&result, "ok"), "error").as_str(),
            Some(expected.as_str())
        );
    }
}

#[test]
fn blocking_bash_spills_output() {
    let cell = concat!(
        "import os; os.environ['ULTRON_BASH_YIELD_AFTER'] = 'off'; ",
        "r = await rlm.host_request('bash', {'command': 'seq 1 3000'}); ",
        "(len(open(r['full_output_path']).read()), r['output'].count(chr(10)))"
    );
    let cells = vec![cell.to_owned()];
    assert_eq!(
        field(field(&replay(&cells, Box::new(AllowAll))[0], "ok"), "result").as_str(),
        Some("(13893, 1999)")
    );
}

#[test]
fn bash_stops_when_cell_aborted() {
    let dir = tempdir();
    let host = Host::new(dir.path(), dir.path().join("jobs"), dir.path(), Box::new(AllowAll));
    let started_file = dir.path().join("started");
    let command = format!("touch '{}' && sleep 600", started_file.display());
    for payload in [
        json_obj([
            ("command", JsonValue::from(command.as_str())),
            ("yield_after", JsonValue::from(300)),
        ]),
        json_obj([("command", JsonValue::from(command.as_str()))]),
    ] {
        let _ = std::fs::remove_file(&started_file);
        let signal = kernel::Signal::new();
        let aborter = signal.clone();
        let mark = started_file.clone();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
            while !mark.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            aborter.abort("cell ended");
        });
        let started = std::time::Instant::now();
        let reply = kernel::HostHandler::handle(
            &host,
            "bash",
            payload.as_object().unwrap().clone(),
            &signal,
        )
        .unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(120));
        assert_eq!(
            (
                field(&reply, "cancelled").as_bool(),
                field(&reply, "timed_out").as_bool(),
                field(&reply, "exit_code"),
                field(&reply, "output").as_str(),
            ),
            (Some(true), Some(false), &JsonValue::Null, Some(""))
        );
        assert_ne!(field(&reply, "running").as_bool(), Some(true));
    }
}
