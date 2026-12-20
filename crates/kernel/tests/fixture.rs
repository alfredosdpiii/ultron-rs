//! Replays `fixtures/session.json`: configuration functions and a scripted runtime.py session.

use std::path::Path;
use std::sync::Arc;

use kernel::{
    EchoHandler, Kernel, LimitOverrides, kernel_environment, kernel_resource_limits,
    rlm_output_budget,
};
use ultron_json::{JsonEncode, JsonMap, JsonValue};

use crate::common::{TempDir, json_obj, repo_root, rlm_dir, test_options};
use crate::traceback_support::without_line_numbers;

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/session.json");
    ultron_json::parse(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

#[test]
fn environment_filters_credentials() {
    let data = fixture();
    for case in data.get("environment").unwrap().as_array().unwrap() {
        let env: Vec<(String, String)> = case
            .get("env")
            .unwrap()
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap().to_string()))
            .collect();
        let kept: JsonMap = kernel_environment(env)
            .into_iter()
            .map(|(name, value)| (name, JsonValue::from(value)))
            .collect();
        assert_eq!(
            JsonValue::Object(kept),
            *case.get("result").unwrap(),
            "{}",
            case.get("env").unwrap()
        );
    }
}

#[test]
fn resource_limits_match_fixture() {
    let data = fixture();
    for case in data.get("limits").unwrap().as_array().unwrap() {
        let env = case.get("env").unwrap().as_object().unwrap().clone();
        let ov = case.get("overrides").unwrap();
        let overrides = LimitOverrides {
            max_memory_mb: ov.get("maxMemoryMb").and_then(JsonValue::as_u64),
            max_cpu_seconds: ov.get("maxCpuSeconds").and_then(JsonValue::as_u64),
        };
        let got = kernel_resource_limits(
            |name| env.get(name).and_then(JsonValue::as_str).map(String::from),
            overrides,
        );
        let got = match got {
            Ok(limits) => json_obj([(
                "ok",
                json_obj([
                    ("maxMemoryMb", JsonValue::from(limits.max_memory_mb)),
                    ("maxCpuSeconds", JsonValue::from(limits.max_cpu_seconds)),
                ]),
            )]),
            Err(error) => json_obj([("error", JsonValue::from(error.message()))]),
        };
        let mut expected = case.as_object().unwrap().clone();
        expected.remove("env");
        expected.remove("overrides");
        assert_eq!(got, JsonValue::Object(expected), "{case}");
    }
}

#[test]
fn output_budget_matches_fixture() {
    let data = fixture();
    for case in data.get("budget").unwrap().as_array().unwrap() {
        let raw = case.get("value").and_then(JsonValue::as_str);
        let expected = case.get("result").unwrap().as_u64().unwrap();
        assert_eq!(rlm_output_budget(raw), expected, "{case}");
    }
}

fn replace_uuids(line: &str, ids: &mut Vec<String>) -> String {
    let mut out = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let is_id = rest.len() >= 36 && rest.is_char_boundary(36) && is_uuid(&rest[..36]);
        if is_id {
            let id = rest[..36].to_string();
            if !ids.contains(&id) {
                ids.push(id.clone());
            }
            let pos = ids.iter().position(|known| *known == id).unwrap() + 1;
            out.push_str(&format!("req-{pos}"));
            rest = &rest[36..];
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

fn normalize_wire(log: &str) -> JsonValue {
    let root = repo_root().canonicalize().unwrap().display().to_string();
    let mut ids: Vec<String> = Vec::new();
    let (mut h2k, mut k2h) = (Vec::new(), Vec::new());
    for entry in log.lines().filter(|line| !line.is_empty()) {
        let entry = ultron_json::parse(entry).unwrap();
        let line = entry.get("line").unwrap().as_str().unwrap();
        let mut out = replace_uuids(line, &mut ids).replace(&root, "<root>");

        while let Some(start) = out.find(r#","cell":"req-"#) {
            let value = start + r#","cell":""#.len();
            let end = value + out[value..].find('"').unwrap() + 1;
            out.replace_range(start..end, "");
        }

        if let Some(start) = out.find("\"pid\":") {
            let digits = out[start + 6..]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            out.replace_range(start + 6..start + 6 + digits, "0");
        }
        match entry.get("dir").unwrap().as_str().unwrap() {
            "h2k" => h2k.push(JsonValue::from(out)),
            _ => k2h.push(JsonValue::from(out)),
        }
    }
    json_obj([("h2k", JsonValue::Array(h2k)), ("k2h", JsonValue::Array(k2h))])
}

fn line_free(value: &JsonValue) -> JsonValue {
    let text = ultron_json::stringify_exact(value);
    ultron_json::parse(&without_line_numbers(&text)).unwrap()
}

fn is_uuid(text: &str) -> bool {
    text.char_indices().all(|(index, ch)| match index {
        8 | 13 | 18 | 23 => ch == '-',
        14 => ch == '4',
        19 => matches!(ch, '8' | '9' | 'a' | 'b'),
        _ => ch.is_ascii_digit() || ('a'..='f').contains(&ch),
    })
}

#[test]
fn session_replays_fixture_and_wire() {
    let data = fixture();
    let directory = TempDir::new("kernel-session-fixture");
    let cwd = directory.path().canonicalize().unwrap();
    let log = cwd.join("protocol.log");
    let rlm = rlm_dir();
    let tap = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tap.py");
    let mut options = test_options(&cwd, tap);
    options.limits = LimitOverrides {
        max_memory_mb: Some(4096),
        max_cpu_seconds: Some(1800),
    };
    options.env = vec![
        (
            "ULTRON_TAP_RUNTIME".into(),
            rlm.join("runtime.py").display().to_string(),
        ),
        ("ULTRON_TAP_LOG".into(), log.display().to_string()),
        (kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()),
        (kernel::env::RLM_OUTPUT_BYTES_ENV.into(), "20000".into()),
    ];

    let kernel = Kernel::new(options, Arc::new(EchoHandler)).unwrap();
    let normalize = |text: &str| {
        text.replace(&rlm.display().to_string(), "<rlm>")
            .replace(&cwd.display().to_string(), "<cwd>")
    };

    let session = data.get("session").unwrap();
    for step in session.get("steps").unwrap().as_array().unwrap() {
        let outcome = if step.get("reset").and_then(JsonValue::as_bool) == Some(true) {
            kernel.reset_scratch()
        } else if let Some(comment) = step.get("comment").and_then(JsonValue::as_u64) {
            kernel.execute(&format!("#{}", "x".repeat(comment as usize)), None, None)
        } else {
            kernel.execute(step.get("code").unwrap().as_str().unwrap(), None, None)
        };

        let got = match outcome {
            Ok(result) => {
                let text = ultron_json::stringify_exact(&result.to_json());
                json_obj([("ok", ultron_json::parse(&normalize(&text)).unwrap())])
            }
            Err(error) => json_obj([("error", JsonValue::from(normalize(error.message())))]),
        };
        let expected = match step.get("ok") {
            Some(ok) => json_obj([("ok", ok.clone())]),
            None => json_obj([("error", step.get("error").unwrap().clone())]),
        };
        assert_eq!(
            line_free(&got),
            line_free(&expected),
            "step {:?}",
            step.get("code")
        );
    }
    kernel.shutdown();
    let wire = normalize_wire(&std::fs::read_to_string(&log).unwrap());
    let expected_wire = session.get("wire").unwrap();
    assert_eq!(
        line_free(wire.get("h2k").unwrap()),
        line_free(expected_wire.get("h2k").unwrap())
    );
    assert_eq!(
        line_free(wire.get("k2h").unwrap()),
        line_free(expected_wire.get("k2h").unwrap())
    );
}
