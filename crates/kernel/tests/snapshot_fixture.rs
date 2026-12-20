//! Replays `fixtures/snapshot.json`: signing/verification tables and scripted kernel sessions.

use std::path::Path;
use std::sync::Arc;

use kernel::{Kernel, LimitOverrides, sign_snapshot, verify_snapshot};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::common::{TempDir, json_obj, repo_root, rlm_dir, test_options};

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/snapshot.json");
    ultron_json::parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

fn key(fixture: &JsonValue, name: &str) -> Vec<u8> {
    let hex = fixture.get(name).unwrap().as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect()
}

#[test]
fn snapshot_signatures_match_fixture() {
    let data = fixture();
    let signing_key = key(&data, "key");
    for case in data.get("sign").unwrap().as_array().unwrap() {
        let content = case.get("content").unwrap().as_str().unwrap();
        let signed = sign_snapshot(&signing_key, content.as_bytes());
        assert_eq!(
            String::from_utf8(signed).unwrap(),
            case.get("signed").unwrap().as_str().unwrap(),
            "{case}"
        );
    }
    for case in data.get("verify").unwrap().as_array().unwrap() {
        let input = case.get("input").unwrap().as_str().unwrap();
        let got = match verify_snapshot(&signing_key, input.as_bytes()) {
            Ok(sha) => json_obj([
                ("input", JsonValue::from(input)),
                ("ok", JsonValue::from(sha)),
            ]),
            Err(error) => json_obj([
                ("input", JsonValue::from(input)),
                ("error", JsonValue::from(error.0)),
                ("name", JsonValue::from("SnapshotIntegrityError")),
            ]),
        };
        assert_eq!(&got, case);
    }
}

fn is_uuid(text: &str) -> bool {
    text.char_indices().all(|(index, ch)| match index {
        8 | 13 | 18 | 23 => ch == '-',
        14 => ch == '4',
        19 => matches!(ch, '8' | '9' | 'a' | 'b'),
        _ => ch.is_ascii_digit() || ('a'..='f').contains(&ch),
    })
}

fn replace_uuids(line: &str, ids: &mut Vec<String>) -> String {
    let mut out = String::new();
    let mut index = 0;
    while index < line.len() {
        let is_id = line.len() - index >= 36
            && line.is_char_boundary(index + 36)
            && is_uuid(&line[index..index + 36]);
        if is_id {
            let id = line[index..index + 36].to_string();
            if !ids.contains(&id) {
                ids.push(id.clone());
            }
            let pos = ids.iter().position(|known| *known == id).unwrap() + 1;
            out.push_str(&format!("req-{pos}"));
            index += 36;
        } else {
            let ch = line[index..].chars().next().unwrap();
            out.push(ch);
            index += ch.len_utf8();
        }
    }
    out
}

fn normalize_wire(log: &str, dir: &str) -> JsonValue {
    let root = repo_root().canonicalize().unwrap().display().to_string();
    let mut ids: Vec<String> = Vec::new();
    let (mut h2k, mut k2h) = (Vec::new(), Vec::new());
    for entry in log.lines().filter(|line| !line.is_empty()) {
        let entry = ultron_json::parse(entry).unwrap();
        let line = entry.get("line").unwrap().as_str().unwrap();
        let mut out = replace_uuids(line, &mut ids);

        if let Some(start) = out.find("\"pid\":") {
            let digits = out[start + 6..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            out.replace_range(start + 6..start + 6 + digits, "0");
        }

        let out = out.replace(dir, "<dir>").replace(&root, "<root>");
        match entry.get("dir").unwrap().as_str().unwrap() {
            "h2k" => h2k.push(JsonValue::from(out)),
            _ => k2h.push(JsonValue::from(out)),
        }
    }
    json_obj([("h2k", JsonValue::Array(h2k)), ("k2h", JsonValue::Array(k2h))])
}

fn apply_file_step(kind: &str, step: &[JsonValue], dir: &Path, other_key: &[u8]) {
    let arg = step[1].as_str().unwrap();
    let file = |label: &str| dir.join(format!("{label}.snapshot"));
    let mut text = if kind == "write" {
        step[2].as_str().unwrap().to_string()
    } else {
        std::fs::read_to_string(file(arg)).unwrap()
    };
    let target = if kind == "write" {
        arg
    } else {
        step[2].as_str().unwrap()
    };
    let content = || text.split('\n').skip(1).collect::<Vec<_>>().join("\n");
    match kind {
        "copy" => {
            for pair in step[3].as_array().unwrap() {
                let items = pair.as_array().unwrap();
                let (from, to) = (items[0].as_str().unwrap(), items[1].as_str().unwrap());
                text = text.replacen(from, to, 1);
            }
        }
        "unsign" => text = content(),
        "foreign" => {
            text = String::from_utf8(sign_snapshot(other_key, content().as_bytes())).unwrap();
        }
        _ => {}
    }
    std::fs::write(file(target), text).unwrap();
}

#[test]
fn snapshot_sessions_replay_fixture() {
    let data = fixture();
    let signing_key = key(&data, "key");
    let other_key = key(&data, "otherKey");
    let directory = TempDir::new("kernel-snap-fixture");
    let dir = directory.path().canonicalize().unwrap();
    let dir_text = dir.display().to_string();
    let file = |label: &str| dir.join(format!("{label}.snapshot"));
    let normalize = |value: JsonValue| -> JsonValue {
        let raw = ultron_json::stringify_exact(&value).replace(&dir_text, "<dir>");
        ultron_json::parse(&raw).unwrap()
    };
    let rlm = rlm_dir();
    let tap = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tap.py");

    for spec in data.get("kernels").unwrap().as_array().unwrap() {
        let name = spec.get("name").unwrap().as_str().unwrap();
        let log = dir.join(format!("{}.log", name.replace(' ', "-")));
        let mut options = test_options(&dir, &tap);
        options.limits = LimitOverrides {
            max_memory_mb: Some(4096),
            max_cpu_seconds: Some(1800),
        };
        options.snapshot_key = Some(signing_key.clone());
        options.snapshot_path = spec
            .get("snapshotPath")
            .and_then(JsonValue::as_str)
            .map(file);
        options.env = vec![
            (
                "ULTRON_TAP_RUNTIME".into(),
                rlm.join("runtime.py").display().to_string(),
            ),
            ("ULTRON_TAP_LOG".into(), log.display().to_string()),
            (kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()),
            (kernel::env::RLM_OUTPUT_BYTES_ENV.into(), "20000".into()),
            ("PYTHONHASHSEED".into(), "0".into()),
        ];
        let kernel = Kernel::new(
            options,
            Arc::new(|_: &str, _: JsonMap, _: &kernel::Signal| Ok(JsonValue::Null)),
        )
        .unwrap();

        for expected in spec.get("steps").unwrap().as_array().unwrap() {
            let step = expected.get("step").unwrap().as_array().unwrap();
            let kind = step[0].as_str().unwrap();
            let arg = step[1].as_str().unwrap();
            if kind == "read" {
                let text = std::fs::read_to_string(file(arg)).unwrap();
                assert_eq!(
                    text,
                    expected.get("file").unwrap().as_str().unwrap(),
                    "{name}: signed file {arg}"
                );
                continue;
            }
            if matches!(kind, "copy" | "unsign" | "foreign" | "write") {
                apply_file_step(kind, step, &dir, &other_key);
                continue;
            }
            let outcome = match kind {
                "execute" => kernel.execute_cell(arg, None, None),
                "snapshot" => kernel.snapshot(Some(&file(arg))),
                _ => kernel.restore(Some(&file(arg))),
            };
            let got = match outcome {
                Ok(reply) => json_obj([
                    ("step", JsonValue::Array(step.clone())),
                    ("ok", normalize(reply.to_json())),
                ]),
                Err(error) => json_obj([
                    ("step", JsonValue::Array(step.clone())),
                    ("error", normalize(JsonValue::from(error.message()))),
                ]),
            };
            assert_eq!(&got, expected, "{name}");
        }

        kernel.shutdown();
        let wire = normalize_wire(&std::fs::read_to_string(&log).unwrap_or_default(), &dir_text);
        assert_eq!(wire, *spec.get("wire").unwrap(), "{name}: protocol lines");
    }
}
