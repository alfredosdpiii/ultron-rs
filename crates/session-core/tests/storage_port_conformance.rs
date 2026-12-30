//! Differential conformance & deterministic stateful property fuzzer across
//! `JournalSessionStorageAdapter` and `MemorySessionStorage` (60 seeds x 250 ops = 15,000 ops).

use serde_json::{Map, Value, json};
use session_core::compaction_op::{self, CompactionOp};
use session_core::recovery::settle;
use session_core::storage_port::ns::{
    BRANCH_TIP, ENTRY_LABEL, LANE_CONFIG, LANE_STATE, OP_PREPARATION, OP_RESULT, OP_STATE,
};
use session_core::storage_port::run::{self, PortRun as Run};
use session_core::storage_port::{
    BranchScanQuery, JournalSessionRepositoryAdapter, MemorySessionRepository, SessionForkOptions, SessionLocator,
    SessionRepositoryPort, SharedSessionStorage, StoragePortError, StorageWriteOp, checkpoints, ledger, names,
};
use session_journal::TestClock;
use std::path::PathBuf;
use tempfile::TempDir;

const FUZZ_SEEDS: u64 = 60;
const OPS_PER_SEED: usize = 250;
const CLOCK_START_MS: i64 = 1_790_000_000_000;
const CLOCK_STEP_MS: i64 = 7;

fn test_temp_root() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&path).expect("mkdir target tmp");
    path
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn gen_range(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

struct DualPair {
    _dir: TempDir,
    journal_repo: JournalSessionRepositoryAdapter,
    memory_repo: MemorySessionRepository,
    journal: SharedSessionStorage,
    memory: SharedSessionStorage,
    branches: Vec<String>,
    keys: Vec<String>,
    list_keys: Vec<String>,
    entry_ids: Vec<String>,
    handed_over: bool,
}

impl DualPair {
    fn new(seed: u64) -> Self {
        let dir = TempDir::new_in(test_temp_root()).unwrap();
        let clock = TestClock::shared(CLOCK_START_MS + (seed as i64) * 100_000, CLOCK_STEP_MS);
        let journal_repo = JournalSessionRepositoryAdapter::with_clock(dir.path(), clock);
        let session_id = format!("diff-seed-{seed:03}");
        let journal = journal_repo.create("/w", Some(&session_id), None).unwrap();

        let memory_repo =
            MemorySessionRepository::with_deterministic_clock(CLOCK_START_MS + (seed as i64) * 100_000, CLOCK_STEP_MS);
        let memory = memory_repo.create("/w", Some(&session_id), None).unwrap();
        // SessionRepo::create consumes one extra clock.now() tick inside JsonlStorage::create.
        let _ = memory.now_ms();

        let init_writes = [StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)];
        let j_rec = journal.commit(&init_writes).unwrap();
        let m_rec = memory.commit(&init_writes).unwrap();
        assert_eq!(j_rec.seqs, m_rec.seqs, "seed {seed}: init seqs diverged");

        Self {
            _dir: dir,
            journal_repo,
            memory_repo,
            journal,
            memory,
            branches: vec!["main".into()],
            keys: vec!["alpha".into(), "beta".into(), "gamma".into()],
            list_keys: vec!["events".into(), "notes".into()],
            entry_ids: Vec::new(),
            handed_over: false,
        }
    }

    fn assert_equivalent(&self, context: &str) {
        let j_entries = norm_vec(self.journal.entries().unwrap());
        let m_entries = norm_vec(self.memory.entries().unwrap());
        assert_eq!(j_entries.len(), m_entries.len(), "{context}: entry count mismatch");
        assert_eq!(
            self.journal.entry_count().unwrap(),
            self.memory.entry_count().unwrap(),
            "{context}: entry_count mismatch"
        );
        assert_eq!(j_entries, m_entries, "{context}: entries diverged");

        for branch in &self.branches {
            assert_eq!(
                self.journal.branch_tip(branch).unwrap(),
                self.memory.branch_tip(branch).unwrap(),
                "{context}: branch_tip({branch}) diverged"
            );
            assert_eq!(
                norm_vec(self.journal.branch_entries(branch).unwrap()),
                norm_vec(self.memory.branch_entries(branch).unwrap()),
                "{context}: branch_entries({branch}) diverged"
            );
        }

        for ns in [
            "ultron.test.kv",
            BRANCH_TIP,
            ENTRY_LABEL,
            LANE_CONFIG,
            LANE_STATE,
            OP_META_NS,
            OP_STATE,
            OP_RESULT,
            OP_PREPARATION,
        ] {
            assert_eq!(
                norm_scalars(self.journal.scan_values(ns, "").unwrap()),
                norm_scalars(self.memory.scan_values(ns, "").unwrap()),
                "{context}: scan_values({ns}) diverged"
            );
        }

        for lk in &self.list_keys {
            assert_eq!(
                self.journal.read_list("ultron.test.list", lk, None).unwrap(),
                self.memory.read_list("ultron.test.list", lk, None).unwrap(),
                "{context}: read_list({lk}) diverged"
            );
        }

        assert_eq!(
            norm_vec(self.journal.usage_rows().unwrap()),
            norm_vec(self.memory.usage_rows().unwrap()),
            "{context}: usage_rows diverged"
        );
        assert_eq!(
            norm_json(self.journal.stats().unwrap()),
            norm_json(self.memory.stats().unwrap()),
            "{context}: stats diverged"
        );
        assert_eq!(
            self.journal.session_name().unwrap(),
            self.memory.session_name().unwrap(),
            "{context}: session_name diverged"
        );
        assert_eq!(
            self.journal.is_handed_over(),
            self.memory.is_handed_over(),
            "{context}: is_handed_over diverged"
        );
    }

    fn reopen_journal_and_verify(&self, context: &str) {
        let reopened = self
            .journal_repo
            .open(&SessionLocator::ByMetadata(self.journal.metadata()))
            .unwrap();
        assert_eq!(
            norm_vec(reopened.entries().unwrap()),
            norm_vec(self.memory.entries().unwrap()),
            "{context}: reopened journal entries diverged from memory"
        );
        assert_eq!(
            norm_vec(reopened.branch_entries("main").unwrap()),
            norm_vec(self.memory.branch_entries("main").unwrap()),
            "{context}: reopened journal main branch diverged"
        );
        assert_eq!(
            norm_vec(reopened.usage_rows().unwrap()),
            norm_vec(self.memory.usage_rows().unwrap()),
            "{context}: reopened journal usage_rows diverged"
        );
        assert_eq!(
            norm_json(reopened.stats().unwrap()),
            norm_json(self.memory.stats().unwrap()),
            "{context}: reopened journal stats diverged"
        );
        assert_eq!(
            reopened.scan_values("ultron.test.kv", "").unwrap(),
            self.memory.scan_values("ultron.test.kv", "").unwrap(),
            "{context}: reopened journal scalars diverged"
        );
    }
}

const OP_META_NS: &str = session_core::storage_port::ns::OP_META;

/// Canonicalize JSON numbers (`0.0` == `0` after JSONL round-trip) and mask wall-clock `message.timestamp`
/// written by `recovery::settle` on synthetic interrupted-assistant entries.
fn norm_number(n: serde_json::Number) -> Value {
    let whole = n
        .as_f64()
        .filter(|f| f.fract() == 0.0 && *f >= (i64::MIN as f64) && *f <= (i64::MAX as f64));
    match whole {
        Some(f) => Value::Number(serde_json::Number::from(f as i64)),
        None => Value::Number(n),
    }
}

fn norm_object(map: Map<String, Value>) -> Value {
    let is_interrupted_msg =
        map.get("stopReason").and_then(Value::as_str) == Some("error") && map.contains_key("errorMessage");
    let is_interrupted_res =
        map.get("error").and_then(|e| e.get("code")).and_then(Value::as_str) == Some("interrupted");
    let mut out = Map::with_capacity(map.len());
    for (k, v) in map {
        let masked = (is_interrupted_msg && k == "timestamp") || (is_interrupted_res && k == "endedAt");
        out.insert(k, if masked { Value::Number(0.into()) } else { norm_json(v) });
    }
    Value::Object(out)
}

fn norm_json(value: Value) -> Value {
    match value {
        Value::Number(n) => norm_number(n),
        Value::Array(arr) => Value::Array(arr.into_iter().map(norm_json).collect()),
        Value::Object(map) => norm_object(map),
        other => other,
    }
}

fn norm_vec(values: Vec<Value>) -> Vec<Value> {
    values.into_iter().map(norm_json).collect()
}

fn norm_scalars(
    values: Vec<session_core::storage_port::StoredScalar>,
) -> Vec<session_core::storage_port::StoredScalar> {
    values
        .into_iter()
        .map(|mut s| {
            s.value = norm_json(s.value);
            s
        })
        .collect()
}

fn user_message(text: &str, ts: i64) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}], "timestamp": ts})
}

fn assistant_message(text: &str, ts: i64, stop_reason: &str) -> Value {
    json!({
        "role": "assistant",
        "content": [{"type": "text", "text": text}],
        "api": "anthropic-messages",
        "provider": "anthropic",
        "model": "claude-sonnet-4-5",
        "usage": {
            "input": 10,
            "output": 5,
            "cacheRead": 0,
            "cacheWrite": 0,
            "totalTokens": 15,
            "cost": {"input": 0.001, "output": 0.002, "cacheRead": 0.0, "cacheWrite": 0.0, "total": 0.003}
        },
        "stopReason": stop_reason,
        "timestamp": ts
    })
}

fn assert_same_error_kind<T: std::fmt::Debug>(
    j: Result<T, StoragePortError>,
    m: Result<T, StoragePortError>,
    context: &str,
) {
    match (j, m) {
        (Err(StoragePortError::PendingAssistantMessage), Err(StoragePortError::PendingAssistantMessage)) => {}
        (Err(StoragePortError::Closed), Err(StoragePortError::Closed)) => {}
        (Err(StoragePortError::UnknownBranch(_)), Err(StoragePortError::UnknownBranch(_))) => {}
        (Err(StoragePortError::InvalidWrite(_)), Err(StoragePortError::InvalidWrite(_))) => {}
        (Err(StoragePortError::NotFound(_)), Err(StoragePortError::NotFound(_))) => {}
        (other_j, other_m) => panic!("{context}: mismatched error outcomes: journal={other_j:?}, memory={other_m:?}"),
    }
}

fn step_fuzz(pair: &mut DualPair, rng: &mut Rng, seed: u64, op_idx: usize) {
    let tag = format!("seed={seed} op={op_idx}");
    let choice = rng.gen_range(100);

    if pair.handed_over {
        let writes = [StorageWriteOp::set_value("ultron.test.kv", "fenced", json!(op_idx))];
        assert_same_error_kind(pair.journal.commit(&writes), pair.memory.commit(&writes), &tag);
        let mut fields = Map::new();
        fields.insert("type".into(), "message".into());
        fields.insert("message".into(), user_message("fenced", op_idx as i64));
        assert_same_error_kind(
            pair.journal.append_branch_entry("main", fields.clone(), &[]),
            pair.memory.append_branch_entry("main", fields, &[]),
            &tag,
        );
        return;
    }

    match choice {
        0..=23 => {
            let branch = pair.branches[rng.gen_range(pair.branches.len())].clone();
            let msg = if choice % 2 == 0 {
                user_message(&format!("u-{seed}-{op_idx}"), op_idx as i64)
            } else {
                assistant_message(&format!("a-{seed}-{op_idx}"), op_idx as i64, "stop")
            };
            let j_id = pair.journal.append_message(&branch, msg.clone()).unwrap();
            let m_id = pair.memory.append_message(&branch, msg).unwrap();
            assert_eq!(j_id, m_id, "{tag}: append_message id mismatch");
            pair.entry_ids.push(j_id);
        }
        24..=33 => {
            let branch = pair.branches[rng.gen_range(pair.branches.len())].clone();
            let key = pair.keys[rng.gen_range(pair.keys.len())].clone();
            let mut fields = Map::new();
            fields.insert("type".into(), "custom".into());
            fields.insert("customType".into(), "roam.note".into());
            fields.insert("data".into(), json!({"op": op_idx, "branch": branch}));
            let extra = [StorageWriteOp::set_value("ultron.test.kv", &key, json!(op_idx))];
            let (j_id, j_rec) = pair
                .journal
                .append_branch_entry(&branch, fields.clone(), &extra)
                .unwrap();
            let (m_id, m_rec) = pair.memory.append_branch_entry(&branch, fields, &extra).unwrap();
            assert_eq!(j_id, m_id, "{tag}: custom entry id mismatch");
            assert_eq!(j_rec.seqs, m_rec.seqs, "{tag}: custom entry seqs mismatch");
            pair.entry_ids.push(j_id);
        }
        34..=43 => {
            let key = pair.keys[rng.gen_range(pair.keys.len())].clone();
            let writes = if choice % 2 == 0 {
                vec![StorageWriteOp::set_value(
                    "ultron.test.kv",
                    &key,
                    json!({"v": op_idx, "s": seed}),
                )]
            } else {
                vec![StorageWriteOp::delete_value("ultron.test.kv", &key)]
            };
            let j_rec = pair.journal.commit(&writes).unwrap();
            let m_rec = pair.memory.commit(&writes).unwrap();
            assert_eq!(j_rec.seqs, m_rec.seqs, "{tag}: scalar commit seqs mismatch");
        }
        44..=51 => {
            let lk = pair.list_keys[rng.gen_range(pair.list_keys.len())].clone();
            let usage_id = format!("u-{seed}-{op_idx}");
            let entry_ref = pair.entry_ids.last().map(String::as_str);
            let writes = vec![
                StorageWriteOp::append_list("ultron.test.list", &lk, json!({"op": op_idx})),
                StorageWriteOp::usage_row(
                    &usage_id,
                    json!({"input": 3, "output": 2, "totalTokens": 5, "cost": {"total": 0.001}}),
                    entry_ref,
                    false,
                    None,
                ),
            ];
            let j_rec = pair.journal.commit(&writes).unwrap();
            let m_rec = pair.memory.commit(&writes).unwrap();
            assert_eq!(j_rec.seqs, m_rec.seqs, "{tag}: list+usage commit seqs mismatch");
        }
        52..=61 => {
            let key = pair.keys[rng.gen_range(pair.keys.len())].clone();
            let mut fields = Map::new();
            fields.insert("type".into(), "message".into());
            fields.insert(
                "message".into(),
                assistant_message("partial-should-rollback", op_idx as i64, "pending"),
            );
            let writes = vec![
                StorageWriteOp::set_value("ultron.test.kv", &key, json!("MUST_NOT_COMMIT")),
                StorageWriteOp::append_list("ultron.test.list", "events", json!("MUST_NOT_COMMIT")),
                StorageWriteOp::entry(&format!("bad-{seed}-{op_idx}"), None, fields),
            ];
            let before_entries = pair.journal.entry_count().unwrap();
            assert_same_error_kind(pair.journal.commit(&writes), pair.memory.commit(&writes), &tag);
            assert_eq!(
                pair.journal.entry_count().unwrap(),
                before_entries,
                "{tag}: pending rollback mutated journal entry_count"
            );
            assert_eq!(
                pair.memory.entry_count().unwrap(),
                before_entries,
                "{tag}: pending rollback mutated memory entry_count"
            );
        }
        62..=69 => {
            if choice < 66 && pair.branches.len() < 4 {
                let new_branch = format!("b{}", pair.branches.len());
                let tip = pair
                    .entry_ids
                    .last()
                    .map_or(Value::Null, |id| Value::String(id.clone()));
                let writes = [StorageWriteOp::set_value(BRANCH_TIP, &new_branch, tip)];
                pair.journal.commit(&writes).unwrap();
                pair.memory.commit(&writes).unwrap();
                pair.branches.push(new_branch);
            } else if !pair.entry_ids.is_empty() {
                let target = pair.entry_ids[rng.gen_range(pair.entry_ids.len())].clone();
                let label = format!("lbl-{op_idx}");
                let j_op =
                    CompactionOp::begin_direct_navigation(pair.journal.as_ref(), Some(&target), Some(&label), None)
                        .unwrap();
                let m_op =
                    CompactionOp::begin_direct_navigation(pair.memory.as_ref(), Some(&target), Some(&label), None)
                        .unwrap();
                let j_tip = j_op.commit_navigation(pair.journal.as_ref()).unwrap();
                let m_tip = m_op.commit_navigation(pair.memory.as_ref()).unwrap();
                assert_eq!(j_tip, m_tip, "{tag}: direct navigation tip mismatch");
            }
        }
        70..=77 => {
            if let Some(first_kept) = pair.entry_ids.last().cloned() {
                let prep = compaction::CompactionPreparation {
                    first_kept_entry_id: first_kept,
                    messages_to_summarize: vec![user_message("sum", 1)],
                    turn_prefix_messages: Vec::new(),
                    is_split_turn: false,
                    tokens_before: 500,
                    previous_summary: None,
                    file_ops: Default::default(),
                    settings: Default::default(),
                };
                let mut j_op = CompactionOp::begin(pair.journal.as_ref(), &prep, &[], None).unwrap();
                let mut m_op = CompactionOp::begin(pair.memory.as_ref(), &prep, &[], None).unwrap();
                if choice % 2 == 0 {
                    j_op.request(pair.journal.as_ref(), ai::retry::RetryPolicy::default())
                        .unwrap();
                    m_op.request(pair.memory.as_ref(), ai::retry::RetryPolicy::default())
                        .unwrap();
                    let mut entry = Map::new();
                    entry.insert("type".into(), "compaction".into());
                    entry.insert("summary".into(), format!("compacted-{op_idx}").into());
                    let j_id = j_op.complete(pair.journal.as_ref(), entry.clone()).unwrap();
                    let m_id = m_op.complete(pair.memory.as_ref(), entry).unwrap();
                    assert_eq!(j_id, m_id, "{tag}: compaction complete id mismatch");
                    pair.entry_ids.push(j_id);
                } else {
                    compaction_op::request_cancel(pair.journal.as_ref(), op_idx as i64).unwrap();
                    compaction_op::request_cancel(pair.memory.as_ref(), op_idx as i64).unwrap();
                    j_op.abort(pair.journal.as_ref()).unwrap();
                    m_op.abort(pair.memory.as_ref()).unwrap();
                }
            }
        }
        78..=84 => {
            if let Some(start) = pair.entry_ids.last().cloned() {
                let query = BranchScanQuery {
                    start,
                    stop_at_type: if choice % 2 == 0 {
                        Some("compaction".into())
                    } else {
                        None
                    },
                    stop_at_id: None,
                    entry_type: if choice == 79 { Some("message".into()) } else { None },
                    custom_type: if choice == 80 { Some("roam.note".into()) } else { None },
                    oldest_first: choice % 3 == 0,
                    limit: Some(1 + (choice % 5)),
                    cursor: None,
                };
                assert_eq!(
                    norm_vec(pair.journal.scan_branch(&query).unwrap()),
                    norm_vec(pair.memory.scan_branch(&query).unwrap()),
                    "{tag}: scan_branch diverged"
                );
            }
            if choice == 82 {
                names::set_user_name(pair.journal.as_ref(), Some(&format!("name-{op_idx}"))).unwrap();
                names::set_user_name(pair.memory.as_ref(), Some(&format!("name-{op_idx}"))).unwrap();
            } else if choice == 83
                && let Some(id) = pair.entry_ids.last().cloned()
            {
                pair.journal
                    .set_entry_label(&id, Some(&format!("tag-{op_idx}")))
                    .unwrap();
                pair.memory
                    .set_entry_label(&id, Some(&format!("tag-{op_idx}")))
                    .unwrap();
            } else if choice == 84 {
                let ck = json!({"turn": op_idx, "head": "abc"});
                let ck_key = format!("cp-{op_idx}");
                checkpoints::put(pair.journal.as_ref(), &ck_key, ck.clone()).unwrap();
                checkpoints::put(pair.memory.as_ref(), &ck_key, ck).unwrap();
                assert_eq!(
                    checkpoints::list(pair.journal.as_ref()),
                    checkpoints::list(pair.memory.as_ref()),
                    "{tag}: checkpoints diverged"
                );
            }
        }
        85..=92 => {
            let cfg = run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]);
            let prompt = user_message(&format!("run-{op_idx}"), op_idx as i64);
            let mut j_run = Run::admit(
                pair.journal.as_ref(),
                cfg.clone(),
                run::default_settings(),
                prompt.clone(),
            )
            .unwrap();
            let mut m_run = Run::admit(pair.memory.as_ref(), cfg, run::default_settings(), prompt).unwrap();
            j_run.begin_assistant(pair.journal.as_ref(), 1000, 200_000).unwrap();
            m_run.begin_assistant(pair.memory.as_ref(), 1000, 200_000).unwrap();
            let partial = assistant_message("streaming...", op_idx as i64, "pending");
            let ev = json!({"type": "start", "partial": partial});
            j_run.stream_event(pair.journal.as_ref(), &ev).unwrap();
            m_run.stream_event(pair.memory.as_ref(), &ev).unwrap();
            j_run.flush_held(pair.journal.as_ref()).unwrap();
            m_run.flush_held(pair.memory.as_ref()).unwrap();
            if choice % 2 == 0 {
                let final_msg = assistant_message(&format!("done-{op_idx}"), op_idx as i64, "stop");
                j_run
                    .commit_assistant(pair.journal.as_ref(), final_msg.clone())
                    .unwrap();
                m_run.commit_assistant(pair.memory.as_ref(), final_msg).unwrap();
                j_run.finish(pair.journal.as_ref(), None).unwrap();
                m_run.finish(pair.memory.as_ref(), None).unwrap();
            } else {
                drop(j_run);
                drop(m_run);
                let j_rec = settle(&mut pair.journal).unwrap();
                let m_rec = settle(&mut pair.memory).unwrap();
                assert_eq!(j_rec.status, m_rec.status, "{tag}: settle status mismatch");
                assert_eq!(j_rec.resume, m_rec.resume, "{tag}: settle resume mismatch");
            }
            if let Some(tip) = pair.journal.branch_tip("main").unwrap().flatten() {
                pair.entry_ids.push(tip);
            }
        }
        93..=96 => {
            let fork_id = format!("fork-{seed}-{op_idx}");
            let opts = if choice % 2 == 0 {
                SessionForkOptions::Tree
            } else if choice == 93 {
                let main_entry = pair
                    .journal
                    .branch_entries("main")
                    .unwrap()
                    .last()
                    .and_then(|e| e.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                SessionForkOptions::Branch {
                    branch: "main".into(),
                    entry_id: main_entry,
                    any_tree_entry: false,
                    before: false,
                }
            } else {
                SessionForkOptions::Branch {
                    branch: "main".into(),
                    entry_id: pair.entry_ids.last().cloned(),
                    any_tree_entry: false,
                    before: true,
                }
            };
            let j_res = pair.journal_repo.fork(
                &SessionLocator::ByMetadata(pair.journal.metadata()),
                &opts,
                Some(&fork_id),
            );
            let m_res = pair.memory_repo.fork(
                &SessionLocator::ByMetadata(pair.memory.metadata()),
                &opts,
                Some(&fork_id),
            );
            match (j_res, m_res) {
                (Ok(j_fork), Ok(m_fork)) => {
                    assert_eq!(
                        norm_vec(j_fork.entries().unwrap()),
                        norm_vec(m_fork.entries().unwrap()),
                        "{tag}: fork entries"
                    );
                    assert_eq!(
                        j_fork.branch_tip("main").unwrap(),
                        m_fork.branch_tip("main").unwrap(),
                        "{tag}: fork tip"
                    );
                    assert_eq!(
                        norm_vec(j_fork.branch_entries("main").unwrap()),
                        norm_vec(m_fork.branch_entries("main").unwrap()),
                        "{tag}: fork branch_entries"
                    );
                    for ns in [
                        BRANCH_TIP,
                        LANE_CONFIG,
                        LANE_STATE,
                        ENTRY_LABEL,
                        "ultron.test.kv",
                        OP_STATE,
                        OP_RESULT,
                    ] {
                        assert_eq!(
                            norm_scalars(j_fork.scan_values(ns, "").unwrap()),
                            norm_scalars(m_fork.scan_values(ns, "").unwrap()),
                            "{tag}: fork scan_values({ns})"
                        );
                    }
                    assert_eq!(
                        j_fork.read_list("ultron.test.list", "events", None).unwrap(),
                        m_fork.read_list("ultron.test.list", "events", None).unwrap(),
                        "{tag}: fork list"
                    );
                }
                (Err(je), Err(me)) => {
                    assert_same_error_kind(Err::<(), _>(je), Err::<(), _>(me), &format!("{tag}: fork error"));
                }
                (other_j, other_m) => {
                    let j_dbg = other_j.map(|s| s.metadata().id);
                    let m_dbg = other_m.map(|s| s.metadata().id);
                    panic!("{tag}: fork outcome mismatch: journal={j_dbg:?}, memory={m_dbg:?}");
                }
            }
        }
        97..=98 => {
            pair.reopen_journal_and_verify(&tag);
        }
        _ => {
            if op_idx + 12 >= OPS_PER_SEED {
                pair.journal.hand_over();
                pair.memory.hand_over();
                pair.handed_over = true;
            } else {
                let doc = json!({"version": 1, "roots": {}});
                let j_w = ledger::writes(pair.journal.as_ref(), &doc, &Default::default());
                let m_w = ledger::writes(pair.memory.as_ref(), &doc, &Default::default());
                assert_eq!(j_w, m_w, "{tag}: ledger writes diverged");
            }
        }
    }
}

#[test]
fn storage_port_differential_stateful_fuzzer_60_seeds_15000_ops() {
    let mut total_ops = 0usize;
    for seed in 0..FUZZ_SEEDS {
        let mut rng = Rng::new(seed);
        let mut pair = DualPair::new(seed);
        for op_idx in 0..OPS_PER_SEED {
            step_fuzz(&mut pair, &mut rng, seed, op_idx);
            total_ops += 1;
            if op_idx % 25 == 24 || op_idx + 1 == OPS_PER_SEED {
                pair.assert_equivalent(&format!("seed={seed} op={op_idx}"));
            }
        }
        pair.reopen_journal_and_verify(&format!("seed={seed} final_reopen"));
    }
    assert_eq!(total_ops, (FUZZ_SEEDS as usize) * OPS_PER_SEED);
    assert!(total_ops >= 12_500);
}

#[test]
fn storage_port_pending_assistant_atomic_rollback_both_adapters() {
    let pair = DualPair::new(9001);
    pair.journal
        .commit(&[StorageWriteOp::set_value("ultron.test.kv", "keep", json!("v1"))])
        .unwrap();
    pair.memory
        .commit(&[StorageWriteOp::set_value("ultron.test.kv", "keep", json!("v1"))])
        .unwrap();

    let mut bad_fields = Map::new();
    bad_fields.insert("type".into(), "message".into());
    bad_fields.insert("message".into(), assistant_message("orphan", 10, "pending"));
    let mixed = [
        StorageWriteOp::set_value("ultron.test.kv", "keep", json!("MUTATED")),
        StorageWriteOp::set_value("ultron.test.kv", "extra", json!("LEAKED")),
        StorageWriteOp::append_list("ultron.test.list", "events", json!("LEAKED")),
        StorageWriteOp::entry("bad-pending-1", None, bad_fields),
    ];

    assert_same_error_kind(
        pair.journal.commit(&mixed),
        pair.memory.commit(&mixed),
        "pending mixed batch",
    );
    assert_eq!(pair.journal.value("ultron.test.kv", "keep").unwrap(), Some(json!("v1")));
    assert_eq!(pair.memory.value("ultron.test.kv", "keep").unwrap(), Some(json!("v1")));
    assert_eq!(pair.journal.value("ultron.test.kv", "extra").unwrap(), None);
    assert_eq!(pair.memory.value("ultron.test.kv", "extra").unwrap(), None);
    assert!(
        pair.journal
            .read_list("ultron.test.list", "events", None)
            .unwrap()
            .is_empty()
    );
    assert!(
        pair.memory
            .read_list("ultron.test.list", "events", None)
            .unwrap()
            .is_empty()
    );
    pair.assert_equivalent("after pending rollback");
    pair.reopen_journal_and_verify("after pending rollback reopen");
}

#[test]
fn storage_port_hand_over_fencing_both_adapters() {
    let pair = DualPair::new(9002);
    let id_j = pair.journal.append_message("main", user_message("before", 1)).unwrap();
    let id_m = pair.memory.append_message("main", user_message("before", 1)).unwrap();
    assert_eq!(id_j, id_m);

    pair.journal.hand_over();
    pair.memory.hand_over();
    assert!(pair.journal.is_handed_over());
    assert!(pair.memory.is_handed_over());

    let writes = [StorageWriteOp::set_value("ultron.test.kv", "after", json!(true))];
    assert_same_error_kind(
        pair.journal.commit(&writes),
        pair.memory.commit(&writes),
        "commit after hand_over",
    );
    let mut fields = Map::new();
    fields.insert("type".into(), "message".into());
    fields.insert("message".into(), user_message("after", 2));
    assert_same_error_kind(
        pair.journal.append_branch_entry("main", fields.clone(), &[]),
        pair.memory.append_branch_entry("main", fields, &[]),
        "append_branch_entry after hand_over",
    );
    pair.assert_equivalent("after hand_over fencing");
}

#[test]
fn storage_port_repository_fork_and_list_parity() {
    let dir = TempDir::new_in(test_temp_root()).unwrap();
    let j_repo = JournalSessionRepositoryAdapter::with_clock(dir.path(), TestClock::shared(CLOCK_START_MS, 5));
    let m_repo = MemorySessionRepository::with_deterministic_clock(CLOCK_START_MS, 5);

    let j_src = j_repo.create("/proj", Some("repo-src"), None).unwrap();
    let m_src = m_repo.create("/proj", Some("repo-src"), None).unwrap();
    let _ = m_src.now_ms();

    let init = [StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)];
    j_src.commit(&init).unwrap();
    m_src.commit(&init).unwrap();

    let e1_j = j_src.append_message("main", user_message("first", 1)).unwrap();
    let e1_m = m_src.append_message("main", user_message("first", 1)).unwrap();
    assert_eq!(e1_j, e1_m);
    let e2_j = j_src
        .append_message("main", assistant_message("reply", 2, "stop"))
        .unwrap();
    let e2_m = m_src
        .append_message("main", assistant_message("reply", 2, "stop"))
        .unwrap();
    assert_eq!(e2_j, e2_m);

    let unconfigured_branch = SessionForkOptions::Branch {
        branch: "main".into(),
        entry_id: Some(e1_j.clone()),
        any_tree_entry: false,
        before: false,
    };
    assert_same_error_kind(
        j_repo
            .fork(
                &SessionLocator::ById("repo-src".into()),
                &unconfigured_branch,
                Some("f-unconfigured"),
            )
            .map(|s| s.metadata().id),
        m_repo
            .fork(
                &SessionLocator::ById("repo-src".into()),
                &unconfigured_branch,
                Some("f-unconfigured"),
            )
            .map(|s| s.metadata().id),
        "branch fork requires configured AgentLane",
    );

    let lane_setup = [
        StorageWriteOp::set_value(
            LANE_CONFIG,
            "main",
            run::lane_config("anthropic", "claude-sonnet-4-5", "medium", &["rlm"]),
        ),
        StorageWriteOp::set_value(
            LANE_STATE,
            "main",
            json!({"currentOperationId": "op-in-flight", "lastOperationId": "op-prev", "inbox": [{"entryId": "x"}]}),
        ),
        StorageWriteOp::set_value(ENTRY_LABEL, &e1_j, json!("keep-label")),
        StorageWriteOp::set_value(ENTRY_LABEL, &e2_j, json!("drop-label")),
        StorageWriteOp::set_value("ultron.test.kv", "extra", json!(42)),
        StorageWriteOp::append_list("ultron.test.list", "events", json!("ev1")),
    ];
    j_src.commit(&lane_setup).unwrap();
    m_src.commit(&lane_setup).unwrap();

    for (tag, opts) in [
        ("tree", SessionForkOptions::Tree),
        (
            "branch-at-e1",
            SessionForkOptions::Branch {
                branch: "main".into(),
                entry_id: Some(e1_j),
                any_tree_entry: false,
                before: false,
            },
        ),
        (
            "branch-before-e2",
            SessionForkOptions::Branch {
                branch: "main".into(),
                entry_id: Some(e2_j),
                any_tree_entry: false,
                before: true,
            },
        ),
    ] {
        let j_f = j_repo
            .fork(
                &SessionLocator::ById("repo-src".into()),
                &opts,
                Some(&format!("f-{tag}")),
            )
            .unwrap();
        let m_f = m_repo
            .fork(
                &SessionLocator::ById("repo-src".into()),
                &opts,
                Some(&format!("f-{tag}")),
            )
            .unwrap();
        assert_eq!(
            norm_vec(j_f.entries().unwrap()),
            norm_vec(m_f.entries().unwrap()),
            "{tag}: entries"
        );
        assert_eq!(
            norm_vec(j_f.branch_entries("main").unwrap()),
            norm_vec(m_f.branch_entries("main").unwrap()),
            "{tag}: branch_entries"
        );
        for ns in [BRANCH_TIP, LANE_CONFIG, LANE_STATE, ENTRY_LABEL, "ultron.test.kv"] {
            assert_eq!(
                norm_scalars(j_f.scan_values(ns, "").unwrap()),
                norm_scalars(m_f.scan_values(ns, "").unwrap()),
                "{tag}: scan_values({ns})"
            );
        }
        assert_eq!(
            j_f.read_list("ultron.test.list", "events", None).unwrap(),
            m_f.read_list("ultron.test.list", "events", None).unwrap(),
            "{tag}: list"
        );
    }

    let j_list = j_repo.list(Some("/proj")).unwrap();
    let m_list = m_repo.list(Some("/proj")).unwrap();
    assert_eq!(j_list.len(), m_list.len());
    assert!(j_repo.find("repo-src").unwrap().is_some());
    assert!(m_repo.find("repo-src").unwrap().is_some());

    j_repo.delete(&SessionLocator::ById("f-tree".into())).unwrap();
    m_repo.delete(&SessionLocator::ById("f-tree".into())).unwrap();
    assert!(j_repo.find("f-tree").unwrap().is_none());
    assert!(m_repo.find("f-tree").unwrap().is_none());
}

fn percentile_us(sorted: &[u128], pct: usize) -> u128 {
    let idx = ((sorted.len().saturating_sub(1)) * pct) / 100;
    sorted[idx]
}

#[test]
fn storage_port_replay_1000_entries_perf() {
    use session_journal::{SessionRepo, SystemClock};
    use std::hint::black_box;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    const ENTRIES: usize = 1000;
    const WARMUP: usize = if cfg!(debug_assertions) { 1 } else { 10 };
    const ITERS: usize = if cfg!(debug_assertions) { 3 } else { 60 };

    let dir = TempDir::new_in(test_temp_root()).unwrap();
    let j_repo = JournalSessionRepositoryAdapter::new(dir.path());
    let m_repo = MemorySessionRepository::new();
    let j_src = j_repo.create("/bench", Some("bench-1000"), None).unwrap();
    let m_src = m_repo.create("/bench", Some("bench-1000"), None).unwrap();

    let init = [StorageWriteOp::set_value(BRANCH_TIP, "main", Value::Null)];
    j_src.commit(&init).unwrap();
    m_src.commit(&init).unwrap();

    for i in 0..ENTRIES {
        let msg = if i % 2 == 0 {
            user_message(&format!("bench-user-turn-{i}"), i as i64)
        } else {
            assistant_message(&format!("bench-assistant-turn-{i}"), i as i64, "stop")
        };
        j_src.append_message("main", msg.clone()).unwrap();
        m_src.append_message("main", msg).unwrap();
    }

    let j_meta = j_src.metadata();
    let raw_repo = SessionRepo::new(dir.path(), Arc::new(Mutex::new(SystemClock)));
    let raw_meta = raw_repo.list(None).into_iter().find(|m| m.id == "bench-1000").unwrap();
    let j_loc = SessionLocator::ByMetadata(j_meta);
    let m_loc = SessionLocator::ByMetadata(m_src.metadata());

    let run_baseline = || {
        let s = raw_repo.open(&raw_meta).unwrap();
        let all = s.state().entries().to_vec();
        let branch = s.branch_entries("main").unwrap();
        assert_eq!(all.len(), ENTRIES);
        assert_eq!(branch.len(), ENTRIES);
        black_box((all.len(), branch.len()))
    };
    let run_journal_port = || {
        let s = j_repo.open(&j_loc).unwrap();
        let all = s.entries().unwrap();
        let branch = s.branch_entries("main").unwrap();
        assert_eq!(all.len(), ENTRIES);
        assert_eq!(branch.len(), ENTRIES);
        black_box((all.len(), branch.len()))
    };
    let run_memory_port = || {
        let s = m_repo.open(&m_loc).unwrap();
        let all = s.entries().unwrap();
        let branch = s.branch_entries("main").unwrap();
        assert_eq!(all.len(), ENTRIES);
        assert_eq!(branch.len(), ENTRIES);
        black_box((all.len(), branch.len()))
    };

    for _ in 0..WARMUP {
        run_baseline();
        run_journal_port();
        run_memory_port();
    }

    let mut base_us = Vec::with_capacity(ITERS);
    let mut jport_us = Vec::with_capacity(ITERS);
    let mut mport_us = Vec::with_capacity(ITERS);

    for iter in 0..ITERS {
        if iter % 2 == 0 {
            let t0 = Instant::now();
            run_baseline();
            base_us.push(t0.elapsed().as_micros());
            let t1 = Instant::now();
            run_journal_port();
            jport_us.push(t1.elapsed().as_micros());
        } else {
            let t1 = Instant::now();
            run_journal_port();
            jport_us.push(t1.elapsed().as_micros());
            let t0 = Instant::now();
            run_baseline();
            base_us.push(t0.elapsed().as_micros());
        }
        let t2 = Instant::now();
        run_memory_port();
        mport_us.push(t2.elapsed().as_micros());
    }

    base_us.sort_unstable();
    jport_us.sort_unstable();
    mport_us.sort_unstable();

    let b_p50 = percentile_us(&base_us, 50);
    let b_p95 = percentile_us(&base_us, 95);
    let b_p99 = percentile_us(&base_us, 99);
    let j_p50 = percentile_us(&jport_us, 50);
    let j_p95 = percentile_us(&jport_us, 95);
    let j_p99 = percentile_us(&jport_us, 99);
    let m_p50 = percentile_us(&mport_us, 50);
    let m_p95 = percentile_us(&mport_us, 95);
    let m_p99 = percentile_us(&mport_us, 99);
    let delta_pct = ((j_p95 as f64 - b_p95 as f64) / (b_p95.max(1) as f64)) * 100.0;

    println!(
        "1000-entry replay perf (us, n={ITERS}):
  baseline SessionJournal: p50={b_p50} p95={b_p95} p99={b_p99}
  JournalStorageAdapter:   p50={j_p50} p95={j_p95} p99={j_p99} (p95 delta={delta_pct:+.2}%)
  InMemoryStorageAdapter:  p50={m_p50} p95={m_p95} p99={m_p99}"
    );
}
