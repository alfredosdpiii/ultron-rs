//! Shared by the fixture replays: runs a recorded scenario's cells through crates/kernel with a `KernelApis`
//! handler and normalizes the outcome exactly as fixtures/generate.mjs does.
#![allow(
    dead_code,
    reason = "shared test helper used across integration test binaries"
)]

use kernel::{HostHandler, Kernel, KernelOptions, Signal};
use kernel_apis::KernelApis;
use kernel_apis::util::Clock;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use ultron_json::{JsonMap, JsonValue};
use ultron_regex::Regex;

pub const FIXED_NOW: i64 = 1_760_000_000_000;

static NULL: JsonValue = JsonValue::Null;

/// Read and write helpers for dynamic JSON values in tests.
pub trait JsonExt {
    fn at(&self, key: &str) -> &JsonValue;
    fn idx(&self, index: usize) -> &JsonValue;
    fn set(&mut self, key: &str, value: JsonValue);
}

impl JsonExt for JsonValue {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, index: usize) -> &JsonValue {
        self.get_index(index).unwrap_or(&NULL)
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        if let Some(map) = self.as_object_mut() {
            map.insert(key.to_string(), value);
        }
    }
}

impl JsonExt for JsonMap {
    fn at(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or(&NULL)
    }

    fn idx(&self, _index: usize) -> &JsonValue {
        &NULL
    }

    fn set(&mut self, key: &str, value: JsonValue) {
        self.insert(key.to_string(), value);
    }
}

pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        let path =
            std::env::temp_dir().join(format!("{prefix}{}", jsrt::random::uuid_v4()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn tempdir() -> std::io::Result<TempDir> {
    TempDir::new("ultron-kernel-apis-test-")
}

pub fn fixture(area: &str) -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("fixtures/{area}.json"));
    ultron_json::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
}

pub fn runtime() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../repo/packages/coding-agent/src/ultron/rlm/runtime.py")
        .canonicalize()
        .expect("runtime.py")
}

/// generate.mjs `normalize`, applied to the JSON text.
pub fn normalize(text: &str, dir: &str) -> String {
    let mut out = text.replace(dir, "<dir>");
    for (pattern, replacement) in [
        (
            r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "<uuid>",
        ),
        (r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z", "<time>"),
        (r#"(durationMs\\*["']):\s?\d+"#, "$1: 0"),
        (
            r#"[^\s"'\\]*ultron-skill-test-[A-Za-z0-9_]+"#,
            "<skilltest>",
        ),
    ] {
        out = Regex::new(pattern).unwrap().replace_all(&out, replacement);
    }
    out
}

/// Files under `dir` (relative path → content), skipping lock directories.
pub fn tree(dir: &Path) -> JsonValue {
    let mut files = JsonMap::new();
    walk_tree(dir, dir, &mut files);
    JsonValue::Object(files)
}

fn walk_tree(root: &Path, path: &Path, files: &mut JsonMap) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    let mut names: Vec<_> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect();
    names.sort();

    for name in names {
        if name == ".lock" {
            continue;
        }
        let full = path.join(&name);
        if full.is_dir() {
            walk_tree(root, &full, files);
            continue;
        }
        let relative = full
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let content = std::fs::read_to_string(&full).unwrap();
        files.insert(relative, content.into());
    }
}

/// The fixture host's other module: `test.clock` advances the fixture clock.
pub fn inner(clock: Arc<AtomicI64>) -> Arc<dyn HostHandler> {
    Arc::new(move |kind: &str, payload: JsonMap, _: &Signal| {
        if kind == "test.clock" {
            let ms = payload.at("ms").as_i64().unwrap();
            return Ok(json!(clock.fetch_add(ms, Ordering::SeqCst) + ms));
        }
        Err(kernel::ops::not_wired(kind))
    })
}

pub struct Made {
    pub handler: KernelApis,
    pub env: Vec<(String, String)>,
    pub state: Box<dyn Fn() -> JsonValue>,
}

pub fn run_scenario(scenario: &JsonValue, make: &dyn Fn(&Path) -> Made) -> JsonValue {
    let temp = TempDir::new("ultron-kernel-apis-").unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let made = make(&dir);
    let mut options = KernelOptions::new(&dir, runtime());
    options
        .env
        .push((kernel::env::RLM_SPILL_DIR_ENV.into(), String::new()));
    options
        .env
        .push(("ULTRON_TMPDIR".into(), dir.to_string_lossy().into_owned()));
    options.env.extend(made.env.clone());
    let kernel = Kernel::new(options, Arc::new(made.handler)).unwrap();
    let mut cells = Vec::new();
    for cell in scenario.at("cells").as_array().unwrap() {
        let code = cell.at("code").as_str().unwrap();
        let result = kernel.execute(code, None, None).unwrap();
        let error = result
            .error
            .map(|error| format!("{}: {}", error.ename, error.evalue));
        cells.push(json!({
            "code": code,
            "status": result.status,
            "stdout": result.stdout,
            "result": result.result,
            "error": error,
        }));
    }
    kernel.shutdown();
    let recorded =
        json!({"name": scenario.at("name"), "cells": cells, "state": (made.state)()});
    ultron_json::parse(&normalize(
        &jsrt::json::stringify(&recorded),
        &dir.to_string_lossy(),
    ))
    .unwrap()
}

pub fn assert_area(area: &str, make: &dyn Fn(&Path) -> Made) {
    let fixture = fixture(area);
    for scenario in fixture.at("scenarios").as_array().unwrap() {
        let actual = run_scenario(scenario, make);
        let (want, got) = (&scenario.at("cells"), &actual.at("cells"));
        for (index, expected) in want.as_array().unwrap().iter().enumerate() {
            assert_eq!(
                got.idx(index),
                expected,
                "{area} / {} / cell {index}",
                scenario.at("name")
            );
        }
        assert_state_matches(
            area,
            scenario.at("name"),
            scenario.at("state"),
            actual.at("state"),
        );
        assert_eq!(actual, *scenario, "{area} / {}", scenario.at("name"));
    }
}

fn assert_state_matches(
    area: &str,
    scenario_name: &JsonValue,
    want: &JsonValue,
    got: &JsonValue,
) {
    let (Some(want), Some(got)) = (want.as_object(), got.as_object()) else {
        return;
    };

    for (key, expected) in want {
        assert_nested_state(area, scenario_name, key, expected, got.at(key));
        assert_eq!(
            got.at(key),
            expected,
            "{area} / {scenario_name} / state {key}"
        );
    }
}

fn assert_nested_state(
    area: &str,
    scenario_name: &JsonValue,
    key: &str,
    expected: &JsonValue,
    actual: &JsonValue,
) {
    let (Some(want), Some(got)) = (expected.as_object(), actual.as_object()) else {
        return;
    };

    for (file, content) in want {
        assert_eq!(
            got.get(file),
            Some(content),
            "{area} / {scenario_name} / state {key}.{file}"
        );
    }
}

pub fn fixed(now: i64) -> Clock {
    Arc::new(move || now)
}
