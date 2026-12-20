//! Replays crates/host/fixtures/cell.json from TypeScript's `executeCell` and `truncateToolOutput`.

use crate::common::{field, parse_json, tempdir};
use host::cell::{CellFormat, cell_output, truncate_tool_output};
use host::secrets::OutputMasker;
use kernel::{CellError, ExecutionResult, Status};
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    parse_json(include_str!("../fixtures/cell.json"))
}

fn as_string(value: &JsonValue) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn execution_result(value: &JsonValue) -> ExecutionResult {
    ExecutionResult {
        status: if field(value, "status").as_str() == Some("ok") {
            Status::Ok
        } else {
            Status::Error
        },
        stdout: as_string(field(value, "stdout")),
        stderr: as_string(field(value, "stderr")),
        result: field(value, "result").as_str().map(str::to_string),
        error: value.get("error").map(|error| CellError {
            ename: as_string(field(error, "ename")),
            evalue: as_string(field(error, "evalue")),
            traceback: field(error, "traceback")
                .as_array()
                .unwrap()
                .iter()
                .map(as_string)
                .collect(),
        }),
    }
}

fn assert_cell_case(index: usize, cell: &JsonValue, format: &CellFormat<'_>) {
    let got = cell_output(&execution_result(field(cell, "result")), format);
    match (field(cell, "ok"), field(cell, "error"), got) {
        (ok, JsonValue::Null, Ok(output)) => {
            assert_eq!(output.text, as_string(field(ok, "text")), "cell {index} text");
            assert_eq!(
                output.masked as u64,
                field(ok, "masked").as_u64().unwrap(),
                "cell {index} masked"
            );
        }
        (JsonValue::Null, error, Err(failure)) => {
            assert_eq!(failure.message, as_string(field(error, "message")), "cell {index} message");
            assert_eq!(failure.ename, as_string(field(error, "ename")), "cell {index} ename");
            assert_eq!(
                failure.masked as u64,
                field(error, "masked").as_u64().unwrap(),
                "cell {index} masked"
            );
        }
        (_, _, got) => panic!("cell {index}: {got:?} where TypeScript gave {cell}"),
    }
}

#[test]
fn cell_output_matches_ts() {
    let masker = OutputMasker::default();
    let format = CellFormat {
        masker: &masker,
        mask_secrets: None,
        max_bytes: 20_000,
        spill_dir: None,
    };
    let data = fixture();
    let cells = field(&data, "cells").as_array().unwrap();
    assert_eq!(cells.len(), 16);
    for (index, cell) in cells.iter().enumerate() {
        assert_cell_case(index, cell, &format);
    }
}

#[test]
fn cell_truncation_matches_ts() {
    for case in field(&fixture(), "truncations").as_array().unwrap() {
        let max = field(case, "maxBytes").as_u64().unwrap() as usize;
        let text = as_string(field(case, "text"));
        assert_eq!(
            truncate_tool_output(&text, max, None),
            as_string(field(case, "out")),
            "{max} bytes of {}",
            text.chars().take(20).collect::<String>()
        );
    }
}

#[test]
fn cell_truncation_spills_text() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir();
    let spill = dir.path().join("lane");
    let text = "y".repeat(3000);
    let out = truncate_tool_output(&text, 1024, Some(&spill));
    let marker = out
        .lines()
        .find(|line| line.starts_with("[... 1976 bytes truncated; full output in "))
        .unwrap();
    let path = marker
        .trim_start_matches("[... 1976 bytes truncated; full output in ")
        .trim_end_matches(" ...]");
    assert!(path.starts_with(&spill.display().to_string()) && path.ends_with("-cell.txt"));
    assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        (mode(&spill), mode(std::path::Path::new(path))),
        (0o700, 0o600)
    );
    for _ in 0..25 {
        truncate_tool_output(&text, 1024, Some(&spill));
    }
    assert_eq!(std::fs::read_dir(&spill).unwrap().count(), 20);
}
