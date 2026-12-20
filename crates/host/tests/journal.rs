//! Replays crates/host/fixtures/journal.json from the TypeScript shell job journal.

use crate::common::{field, json_arr, json_obj, parse_json, tempdir};
use host::journal::{JobRecord, job_event, job_summary, persisted, restore_durable};
use std::path::Path;
use ultron_json::JsonValue;

fn fixture() -> JsonValue {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/journal.json");
    parse_json(&std::fs::read_to_string(path).unwrap())
}

fn swap(value: &JsonValue, from: &str, to: &str) -> JsonValue {
    parse_json(&value.to_string().replace(from, to))
}

fn restored(scenario: &JsonValue, dir: &Path, now: u64) -> Result<host::journal::Restored, String> {
    for (id, text) in field(scenario, "files").as_object().unwrap() {
        std::fs::write(dir.join(format!("{id}.log")), text.as_str().unwrap()).unwrap();
    }
    let saved = swap(field(scenario, "saved"), "<dir>", dir.to_str().unwrap());
    restore_durable(if saved.is_null() { None } else { Some(&saved) }, now)
}

#[test]
fn journal_summaries_match_ts() {
    let data = fixture();
    let scenario = &field(&data, "scenarios").as_array().unwrap()[0];
    let dir = tempdir();
    let records = restored(scenario, dir.path(), field(&data, "now").as_u64().unwrap())
        .unwrap()
        .records;
    let got: Vec<JsonValue> = records
        .iter()
        .rev()
        .map(|job| {
            json_arr([
                JsonValue::from(job.id.as_str()),
                JsonValue::from(job_summary(job, 240)),
                JsonValue::from(job_summary(job, 20)),
            ])
        })
        .collect();
    assert_eq!(json_arr(got), *field(scenario, "summaries"));
}

#[test]
fn host_journal_round_trips_records() {
    let data = fixture();
    let scenario = &field(&data, "scenarios").as_array().unwrap()[0];
    let jobs = field(field(scenario, "saved"), "jobs").as_array().unwrap();
    let records: Vec<JobRecord> = jobs.iter().map(JobRecord::from_value).collect();
    let document = persisted(&records);
    let again: Vec<JobRecord> = field(&document, "jobs")
        .as_array()
        .unwrap()
        .iter()
        .map(JobRecord::from_value)
        .collect();

    assert_eq!(again.len(), 6);
    assert_eq!(again[5].tail, "");
    assert_eq!(
        again[5].error.as_deref(),
        Some("timed out after 2s; process tree killed")
    );
    assert_eq!(again[5].timeout, Some(2.0));
    let timeout_val = field(&field(&document, "jobs").as_array().unwrap()[5], "timeout");
    assert_eq!(timeout_val.as_i64(), Some(2));
}

#[test]
fn job_done_events_match_worker() {
    let record = JobRecord::from_value(&json_obj([
        ("id", JsonValue::from("job-0000abcd")),
        ("lane", JsonValue::from("w1")),
        ("rootId", JsonValue::from("root-7")),
        ("command", JsonValue::from("make")),
        ("status", JsonValue::from("completed")),
        ("exitCode", JsonValue::from(2)),
        ("tail", JsonValue::from("a\n\n b \nc\nd\n")),
    ]));

    assert_eq!(job_event(&record, true, false), None);
    assert_eq!(job_event(&record, false, true), None);

    let expected = json_obj([
        ("kind", JsonValue::from("job_done")),
        ("id", JsonValue::from("job-0000abcd")),
        ("status", JsonValue::from("completed")),
        ("summary", JsonValue::from("exit 2; b | c | d")),
        ("fetch", JsonValue::from("await rlm.job(\"job-0000abcd\")")),
        ("lane", JsonValue::from("w1")),
        ("rootId", JsonValue::from("root-7")),
    ]);
    assert_eq!(job_event(&record, false, false), Some(expected));
    let mut no_root = record;
    no_root.root_id = None;
    assert!(
        job_event(&no_root, false, false)
            .unwrap()
            .get("rootId")
            .is_none()
    );
}
