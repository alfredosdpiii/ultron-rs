//! The shell job journal (session value `ultron.module/jobs`) and job-done events.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use ultron_json::{JsonMap, JsonValue};

pub const JOURNAL_NAMESPACE: &str = "ultron.module/jobs";
const JOURNAL_VERSION: u64 = 1;
const JOB_TEXT_BYTES: u64 = 16 * 1024;

/// A shell job's state, as journals and replies name it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Running,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// A TypeScript journal's running job after a restart (no process to follow).
    Interrupted,
    /// Its process ended while no worker followed it and left no exit status.
    Lost,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
            Status::TimedOut => "timed_out",
            Status::Interrupted => "interrupted",
            Status::Lost => "lost",
        }
    }

    fn from_name(name: &str) -> Status {
        match name {
            "running" => Status::Running,
            "completed" => Status::Completed,
            "cancelled" => Status::Cancelled,
            "timed_out" => Status::TimedOut,
            "interrupted" => Status::Interrupted,
            "lost" => Status::Lost,
            _ => Status::Failed,
        }
    }
}

/// One journaled job (camelCase on the wire, as TypeScript stores it).
#[derive(Clone, Debug, PartialEq)]
pub struct JobRecord {
    pub id: String,
    pub lane: String,
    pub root_id: Option<String>,
    pub command: String,
    pub cwd: String,
    pub timeout: Option<f64>,
    pub status: Status,
    pub exit_code: Option<i64>,
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub output_path: String,
    pub output_bytes: u64,
    pub retained_bytes: u64,
    pub tail: String,
    pub error: Option<String>,
    /// The job's keeper process (its process group leader) and its start time in clock ticks since boot.
    pub pid: Option<i64>,
    pub pid_start: Option<u64>,
}

fn text_of(value: &JsonValue, key: &str) -> String {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn int_of(value: &JsonValue, key: &str) -> Option<u64> {
    value
        .get(key)
        .and_then(|item| item.as_u64().or_else(|| item.as_f64().map(|num| num as u64)))
}

fn js_number(value: f64) -> JsonValue {
    jsrt::json::number(value)
}

impl JobRecord {
    pub fn from_value(value: &JsonValue) -> JobRecord {
        let opt_str = |key: &str| value.get(key).and_then(JsonValue::as_str).map(str::to_owned);

        JobRecord {
            id: text_of(value, "id"),
            lane: text_of(value, "lane"),
            root_id: opt_str("rootId"),
            command: text_of(value, "command"),
            cwd: text_of(value, "cwd"),

            timeout: value.get("timeout").and_then(JsonValue::as_f64),
            status: Status::from_name(&text_of(value, "status")),
            exit_code: value.get("exitCode").and_then(JsonValue::as_i64),
            started_at: int_of(value, "startedAt").unwrap_or(0),
            ended_at: int_of(value, "endedAt"),

            output_path: text_of(value, "outputPath"),
            output_bytes: int_of(value, "outputBytes").unwrap_or(0),
            retained_bytes: int_of(value, "retainedBytes").unwrap_or(0),
            tail: text_of(value, "tail"),
            error: opt_str("error"),

            pid: value.get("pid").and_then(JsonValue::as_i64),
            pid_start: int_of(value, "pidStart"),
        }
    }

    pub fn to_value(&self) -> JsonValue {
        let mut map = JsonMap::new();

        map.insert("id".into(), JsonValue::from(self.id.as_str()));
        map.insert("lane".into(), JsonValue::from(self.lane.as_str()));
        map.insert(
            "rootId".into(),
            self.root_id.as_deref().map_or(JsonValue::Null, JsonValue::from),
        );
        map.insert("command".into(), JsonValue::from(self.command.as_str()));
        map.insert("cwd".into(), JsonValue::from(self.cwd.as_str()));

        map.insert("timeout".into(), self.timeout.map_or(JsonValue::Null, js_number));
        map.insert("status".into(), JsonValue::from(self.status.as_str()));
        map.insert("exitCode".into(), self.exit_code.map_or(JsonValue::Null, JsonValue::from));
        map.insert("startedAt".into(), JsonValue::from(self.started_at));
        map.insert("endedAt".into(), self.ended_at.map_or(JsonValue::Null, JsonValue::from));

        map.insert("outputPath".into(), JsonValue::from(self.output_path.as_str()));
        map.insert("outputBytes".into(), JsonValue::from(self.output_bytes));
        map.insert("retainedBytes".into(), JsonValue::from(self.retained_bytes));
        map.insert("tail".into(), JsonValue::from(self.tail.as_str()));

        if let Some(error) = &self.error {
            map.insert("error".into(), JsonValue::from(error.as_str()));
        }
        if let Some(pid) = self.pid {
            map.insert("pid".into(), JsonValue::from(pid));
        }
        if let Some(start) = self.pid_start {
            map.insert("pidStart".into(), JsonValue::from(start));
        }
        JsonValue::Object(map)
    }
}

fn read_text(path: &str, cursor: u64, max: u64) -> String {
    let mut buffer = Vec::new();
    if let Ok(mut file) = File::open(path)
        && file.seek(SeekFrom::Start(cursor)).is_ok()
    {
        let _ = file.take(max).read_to_end(&mut buffer);
    }
    String::from_utf8_lossy(&buffer).into_owned()
}

fn keep_tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn file_tail(record: &JobRecord) -> String {
    if record.retained_bytes != record.output_bytes || record.retained_bytes == 0 {
        return String::new();
    }
    let half = JOB_TEXT_BYTES / 2;
    let text = read_text(
        &record.output_path,
        record.retained_bytes.saturating_sub(half + 4),
        half + 4,
    );
    keep_tail(&text, half as usize).to_owned()
}

/// The jobs restored from a journal, and the document to write back when restoring changed a record.
pub struct Restored {
    pub records: Vec<JobRecord>,
    pub persist: Option<JsonValue>,
}

fn saved_jobs(saved: Option<&JsonValue>) -> Result<Vec<JsonValue>, String> {
    let Some(JsonValue::Object(document)) = saved else {
        return Ok(Vec::new());
    };
    if let Some(version) = document.get("version")
        && version.as_f64() != Some(JOURNAL_VERSION as f64)
    {
        return Err(format!(
            concat!(
                "Cannot resume: session value {ns} has format version {version}, ",
                "but this Ultron reads only format version {expected}. It was left unchanged; ",
                "open the session with the Ultron version that wrote it, or upgrade."
            ),
            ns = JOURNAL_NAMESPACE,
            version = version,
            expected = JOURNAL_VERSION,
        ));
    }
    Ok(document
        .get("jobs")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default())
}

/// Restore the journal (`saved` is the session value, None when unset) at time `now` (ms).
pub fn restore_durable(saved: Option<&JsonValue>, now: u64) -> Result<Restored, String> {
    let jobs = saved_jobs(saved)?;

    let mut changed = false;
    let records = jobs
        .iter()
        .map(|entry| {
            let mut job = JobRecord::from_value(entry);
            if job.tail.is_empty() {
                job.tail = file_tail(&job);
            }
            if job.status == Status::Running && job.pid.is_none() {
                changed = true;
                job.status = Status::Interrupted;
                job.ended_at = Some(job.ended_at.unwrap_or(now));
                job.error = Some("worker restarted".into());
            }
            job
        })
        .collect::<Vec<_>>();

    let persist = changed.then(|| persisted(&records));
    Ok(Restored { records, persist })
}

/// The journal document: every record with its tail left out.
pub fn persisted(records: &[JobRecord]) -> JsonValue {
    let jobs: Vec<JsonValue> = records
        .iter()
        .map(|record| {
            let mut value = record.to_value();
            if let Some(obj) = value.as_object_mut() {
                obj.insert("tail".into(), JsonValue::from(""));
            }
            value
        })
        .collect();
    let mut map = JsonMap::new();
    map.insert("version".into(), JsonValue::from(JOURNAL_VERSION));
    map.insert("jobs".into(), JsonValue::Array(jobs));
    JsonValue::Object(map)
}

/// One-line completion summary: the last three non-empty output lines, at most `max_chars` UTF-16 units.
pub fn job_summary(record: &JobRecord, max_chars: usize) -> String {
    let lines: Vec<&str> = record
        .tail
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let text = lines[lines.len().saturating_sub(3)..].join(" | ");
    let status = match (record.status, &record.error) {
        (Status::Completed, _) => format!(
            "exit {}",
            record
                .exit_code
                .map_or("null".to_owned(), |code| code.to_string())
        ),
        (status, Some(error)) if !error.is_empty() => format!("{}: {error}", status.as_str()),
        (status, _) => status.as_str().to_owned(),
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let body = if units.len() > max_chars {
        format!(
            "…{}",
            String::from_utf16_lossy(&units[units.len() - (max_chars - 1)..])
        )
    } else {
        text
    };
    if body.is_empty() {
        status
    } else {
        format!("{status}; {body}")
    }
}

/// The `job_done` event for a job that ended while nobody waited on it and its root turn was not aborted.
pub fn job_event(record: &JobRecord, awaited: bool, root_aborted: bool) -> Option<JsonValue> {
    if awaited || root_aborted {
        return None;
    }
    let mut map = JsonMap::new();
    map.insert("kind".into(), JsonValue::from("job_done"));
    map.insert("id".into(), JsonValue::from(record.id.as_str()));
    map.insert("status".into(), JsonValue::from(record.status.as_str()));
    map.insert("summary".into(), JsonValue::from(job_summary(record, 240)));
    map.insert(
        "fetch".into(),
        JsonValue::from(format!("await rlm.job(\"{}\")", record.id)),
    );
    map.insert("lane".into(), JsonValue::from(record.lane.as_str()));
    if let Some(root) = &record.root_id {
        map.insert("rootId".into(), JsonValue::from(root.as_str()));
    }
    Some(JsonValue::Object(map))
}
