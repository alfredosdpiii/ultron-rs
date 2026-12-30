use crate::conformance::{base_content, delta_content, doc_create, make_entry, make_pending_task, test_tempdir};
use durable::{
    BatchCommitResult, ConversationId, ConversationOwner, ConversationParent, ConversationQuery, ConversationRecord,
    DocumentAddress, DocumentCopySource, DocumentFork, DocumentHistory, DocumentId, DocumentPoint, DocumentQuery,
    DocumentScope, EntryId, EntryQuery, JoinPolicy, MemoryStorage, ROOT_CONVERSATION_ID, ScanOrder, Seq, SignalKey,
    Storage, StorageWrite, SubmissionId, SubmissionQuery, SubmissionRecord, SubmissionStatus, SubmissionType, TaskId,
    TaskOutcome, TaskQuery, TaskState, TaskStatus, WakeReason,
};
use roam_data::{SqliteDurableStore, SqliteOpenOptions};
use serde_json::json;
use tempfile::TempDir;

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e3779b97f4a7c15)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn pick(&mut self, bound: usize) -> usize {
        (self.next_u64() as usize) % bound
    }
}

struct FuzzDoc {
    id: DocumentId,
    conv: ConversationId,
    kind: String,
    key: Option<String>,
    rewindable: bool,
    version: u64,
    retired: bool,
}

struct FuzzEnv {
    mem: MemoryStorage,
    sql: SqliteDurableStore,
    db_path: std::path::PathBuf,
    convs: Vec<ConversationId>,
    entries_by_conv: Vec<(ConversationId, EntryId)>,
    tasks: Vec<TaskId>,
    subs: Vec<(SubmissionId, ConversationId, String)>,
    docs: Vec<FuzzDoc>,
    seqs: Vec<Seq>,
    counter: u64,
}

impl FuzzEnv {
    fn new(dir: &TempDir, seed: u64) -> Self {
        let db_path = dir.path().join(format!("fuzz_{seed}.sqlite"));
        let mut mem = MemoryStorage::new();
        let mut sql = SqliteDurableStore::open(&db_path, SqliteOpenOptions::normal()).unwrap();
        let root_write = vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }];
        let s_m = mem.commit(root_write.clone()).unwrap();
        let s_s = sql.commit(root_write).unwrap();
        assert_eq!(s_m, s_s);
        Self {
            mem,
            sql,
            db_path,
            convs: vec![ROOT_CONVERSATION_ID],
            entries_by_conv: Vec::new(),
            tasks: Vec::new(),
            subs: Vec::new(),
            docs: Vec::new(),
            seqs: vec![s_m],
            counter: 0,
        }
    }

    fn mint_both(&mut self) -> u64 {
        let a = self.mem.mint_id().unwrap();
        let b = self.sql.mint_id().unwrap();
        assert_eq!(a, b);
        a
    }

    fn reopen_sql(&mut self) {
        self.sql.close().unwrap();
        self.sql = SqliteDurableStore::open(&self.db_path, SqliteOpenOptions::normal()).unwrap();
    }

    fn commit_both_batches(&mut self, batches: Vec<Vec<StorageWrite>>) -> (usize, Vec<Seq>) {
        let mut r_mem = Vec::new();
        let mut r_sql = Vec::new();
        let res_mem = self
            .mem
            .commit_batches(batches.clone(), &mut |idx, seq| r_mem.push((idx, seq)))
            .unwrap();
        let res_sql = self
            .sql
            .commit_batches(batches, &mut |idx, seq| r_sql.push((idx, seq)))
            .unwrap();
        assert_eq!(r_mem, r_sql, "receipt mismatch");
        match (&res_mem, &res_sql) {
            (BatchCommitResult::Stored { stored: a }, BatchCommitResult::Stored { stored: b }) => {
                assert_eq!(a, b);
            }
            (
                BatchCommitResult::Refused { stored: a, error: ea },
                BatchCommitResult::Refused { stored: b, error: eb },
            ) => {
                assert_eq!(a, b);
                assert_eq!(ea.name(), eb.name());
            }
            _ => panic!("commit result divergence: mem={res_mem:?} sql={res_sql:?}"),
        }
        let seqs: Vec<Seq> = r_mem.iter().map(|(_, s)| *s).collect();
        self.seqs.extend(seqs.iter().copied());
        (res_mem.stored(), seqs)
    }

    fn op_append_entry(&mut self, rng: &mut Rng) {
        let conv = self.convs[rng.pick(self.convs.len())];
        let id = EntryId(self.mint_both());
        let mut entry = make_entry(id, conv);
        if !self.entries_by_conv.is_empty() && rng.pick(4) == 0 {
            let head = self.entries_by_conv[rng.pick(self.entries_by_conv.len())].1;
            entry.head = Some(head);
        }
        let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::Entry { value: entry }]]);
        assert_eq!(stored, 1);
        self.entries_by_conv.push((conv, id));
    }

    fn op_fork_conversation(&mut self, rng: &mut Rng) {
        if self.entries_by_conv.is_empty() {
            self.op_append_entry(rng);
            return;
        }
        let (parent_conv, at) = self.entries_by_conv[rng.pick(self.entries_by_conv.len())];
        let owner = if !self.tasks.is_empty() && rng.pick(2) == 0 {
            Some(ConversationOwner {
                conversation_id: parent_conv,
                task_id: self.tasks[rng.pick(self.tasks.len())],
            })
        } else {
            None
        };
        let cid = ConversationId(self.mint_both());
        let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: cid,
                parent: Some(ConversationParent {
                    conversation_id: parent_conv,
                    at,
                }),
                owner,
            },
        }]]);
        assert_eq!(stored, 1);
        self.convs.push(cid);
    }

    fn op_upsert_task(&mut self, rng: &mut Rng) {
        let conv = self.convs[rng.pick(self.convs.len())];
        let (tid, is_new) = if !self.tasks.is_empty() && rng.pick(2) == 0 {
            (self.tasks[rng.pick(self.tasks.len())], false)
        } else {
            (TaskId(self.mint_both()), true)
        };
        let mut task = make_pending_task(tid, conv, "fuzz");
        task.background = rng.pick(3) == 0;
        task.abort_requested = rng.pick(4) == 0;
        task.state = match rng.pick(7) {
            0 => TaskState::Pending {
                checkpoint: json!({ "step": self.counter }),
            },
            1 => TaskState::PendingWoken {
                checkpoint: json!({ "step": self.counter }),
                wake: WakeReason::Time,
            },
            2 => TaskState::RunningWoken {
                checkpoint: json!({ "step": self.counter }),
                wake: WakeReason::Signal {
                    signal: "sig.a".to_owned(),
                    key: "k1".to_owned(),
                },
            },
            3 => TaskState::Waiting {
                checkpoint: json!({ "step": self.counter }),
                on: self.tasks.iter().take(2).copied().collect(),
                policy: if rng.pick(2) == 0 {
                    JoinPolicy::Any
                } else {
                    JoinPolicy::AllSettled
                },
            },
            4 => TaskState::Sleeping {
                checkpoint: json!({ "step": self.counter }),
                until: Some(50_000 + self.counter),
                signals: Some(vec![SignalKey {
                    signal: "sig.a".to_owned(),
                    key: "k1".to_owned(),
                }]),
            },
            5 => TaskState::Completing {
                outcome: TaskOutcome::Completed {
                    result: json!({ "ok": true }),
                },
            },
            _ => TaskState::Terminal {
                outcome: TaskOutcome::Completed {
                    result: json!({ "done": self.counter }),
                },
            },
        };
        let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::Task { value: task }]]);
        assert_eq!(stored, 1);
        if is_new {
            self.tasks.push(tid);
        }
    }

    fn op_upsert_submission(&mut self, rng: &mut Rng) {
        let conv = self.convs[rng.pick(self.convs.len())];
        let (sid, req, is_new) = if !self.subs.is_empty() && rng.pick(2) == 0 {
            let (id, _, r) = self.subs[rng.pick(self.subs.len())].clone();
            (id, r, false)
        } else {
            let id = SubmissionId(self.mint_both());
            (id, format!("req-{}", id.0), true)
        };
        let kind = match rng.pick(3) {
            0 => SubmissionType::Input,
            1 => SubmissionType::Write,
            _ => SubmissionType::Continue,
        };
        let status = match (kind, rng.pick(3)) {
            (SubmissionType::Continue, 0) => SubmissionStatus::Placed,
            (SubmissionType::Continue, 1) => SubmissionStatus::Done,
            (SubmissionType::Continue, _) => SubmissionStatus::Unanswered,
            (_, 0) => SubmissionStatus::Queued,
            (_, 1) => SubmissionStatus::Placed,
            (_, _) => SubmissionStatus::Done,
        };
        let rec = SubmissionRecord {
            id: sid,
            conversation_id: conv,
            request_id: Some(req.clone()),
            kind,
            status,
            entry: None,
            answer: None,
            reason: (status == SubmissionStatus::Unanswered).then(|| "fuzz".to_owned()),
            detail: None,
        };
        let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::Submission { value: rec }]]);
        assert_eq!(stored, 1);
        if is_new {
            self.subs.push((sid, conv, req));
        }
    }

    fn op_document_step(&mut self, rng: &mut Rng) {
        let live_indices: Vec<usize> = self
            .docs
            .iter()
            .enumerate()
            .filter(|(_, d)| !d.retired)
            .map(|(i, _)| i)
            .collect();
        if live_indices.is_empty() || rng.pick(3) == 0 {
            let conv = self.convs[rng.pick(self.convs.len())];
            let id = DocumentId(self.mint_both());
            let rewindable = rng.pick(2) == 0;
            let key = Some(format!("k-{}", self.counter));
            let kind = "fuzz.doc".to_owned();
            let rec = doc_create(
                id,
                &kind,
                DocumentScope::Conversation { conversation_id: conv },
                key.as_deref(),
                Some(if rewindable {
                    DocumentHistory::Rewindable
                } else {
                    DocumentHistory::Latest
                }),
                Some(DocumentFork::AsOf),
            );
            let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::DocumentCreate {
                record: rec,
                content: base_content(1, json!({ "n": self.counter })),
            }]]);
            assert_eq!(stored, 1);
            self.docs.push(FuzzDoc {
                id,
                conv,
                kind,
                key,
                rewindable,
                version: 1,
                retired: false,
            });
            return;
        }
        let idx = live_indices[rng.pick(live_indices.len())];
        let action = rng.pick(4);
        let doc_id = self.docs[idx].id;
        let version = self.docs[idx].version;
        match action {
            0 => {
                let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::DocumentChange {
                    id: doc_id,
                    content: delta_content(version, json!([["s", ["n"], self.counter]])),
                }]]);
                assert_eq!(stored, 1);
            }
            1 => {
                let next_ver = version + 1;
                let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::DocumentChange {
                    id: doc_id,
                    content: base_content(next_ver, json!({ "n": self.counter, "v": next_ver })),
                }]]);
                assert_eq!(stored, 1);
                self.docs[idx].version = next_ver;
            }
            2 => {
                let target_conv = self.convs[rng.pick(self.convs.len())];
                if target_conv != self.docs[idx].conv {
                    let copy_id = DocumentId(self.mint_both());
                    let rec = doc_create(
                        copy_id,
                        &self.docs[idx].kind,
                        DocumentScope::Conversation {
                            conversation_id: target_conv,
                        },
                        self.docs[idx].key.as_deref(),
                        Some(if self.docs[idx].rewindable {
                            DocumentHistory::Rewindable
                        } else {
                            DocumentHistory::Latest
                        }),
                        Some(DocumentFork::AsOf),
                    );
                    let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::DocumentCopy {
                        record: rec,
                        source: DocumentCopySource {
                            id: doc_id,
                            at: DocumentPoint::Current,
                        },
                    }]]);
                    if stored == 1 {
                        let d = &self.docs[idx];
                        self.docs.push(FuzzDoc {
                            id: copy_id,
                            conv: target_conv,
                            kind: d.kind.clone(),
                            key: d.key.clone(),
                            rewindable: d.rewindable,
                            version: d.version,
                            retired: false,
                        });
                    }
                }
            }
            _ => {
                let (stored, _) = self.commit_both_batches(vec![vec![StorageWrite::DocumentRetire { id: doc_id }]]);
                assert_eq!(stored, 1);
                self.docs[idx].retired = true;
            }
        }
    }

    fn op_partial_prefix_and_refusal(&mut self, rng: &mut Rng) {
        let conv = self.convs[rng.pick(self.convs.len())];
        let good_entry = EntryId(self.mint_both());
        let refused_doc = DocumentId(self.mint_both());
        let after_entry = EntryId(self.mint_both());
        let bad_batch = if rng.pick(2) == 0 {
            vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }]
        } else {
            vec![
                StorageWrite::DocumentCreate {
                    record: doc_create(refused_doc, "bad.twice", DocumentScope::Session, None, None, None),
                    content: base_content(1, json!({ "a": 1 })),
                },
                StorageWrite::DocumentChange {
                    id: refused_doc,
                    content: delta_content(1, json!([["s", ["a"], 2]])),
                },
            ]
        };
        let (stored, _) = self.commit_both_batches(vec![
            vec![StorageWrite::Entry {
                value: make_entry(good_entry, conv),
            }],
            bad_batch,
            vec![StorageWrite::Entry {
                value: make_entry(after_entry, conv),
            }],
        ]);
        assert_eq!(stored, 1);
        self.entries_by_conv.push((conv, good_entry));
    }

    fn assert_parity_reads(&self, rng: &mut Rng) {
        let conv = self.convs[rng.pick(self.convs.len())];
        let order = if rng.pick(2) == 0 {
            ScanOrder::Ascending
        } else {
            ScanOrder::Descending
        };
        assert_eq!(
            self.mem
                .scan_conversations(
                    &ConversationQuery {
                        order: Some(order),
                        ..ConversationQuery::default()
                    },
                    5,
                    None
                )
                .unwrap(),
            self.sql
                .scan_conversations(
                    &ConversationQuery {
                        order: Some(order),
                        ..ConversationQuery::default()
                    },
                    5,
                    None
                )
                .unwrap()
        );
        let eq = EntryQuery {
            conversation_id: conv,
            min_entry_id: None,
            max_entry_id: None,
            order: Some(order),
        };
        assert_eq!(
            self.mem.scan_entries(&eq, 6, None).unwrap(),
            self.sql.scan_entries(&eq, 6, None).unwrap()
        );
        assert_eq!(
            self.mem.find_latest_head_marker(conv, None).unwrap(),
            self.sql.find_latest_head_marker(conv, None).unwrap()
        );
        let tq = TaskQuery {
            status: Some(match rng.pick(3) {
                0 => TaskStatus::Sleeping,
                1 => TaskStatus::Waiting,
                _ => TaskStatus::Pending,
            }),
            order: Some(order),
            ..TaskQuery::default()
        };
        assert_eq!(
            self.mem.scan_tasks(&tq, 6, None).unwrap(),
            self.sql.scan_tasks(&tq, 6, None).unwrap()
        );
        assert_eq!(
            self.mem.scan_submissions(&SubmissionQuery::default(), 6, None).unwrap(),
            self.sql.scan_submissions(&SubmissionQuery::default(), 6, None).unwrap()
        );
        if !self.docs.is_empty() {
            let d = &self.docs[rng.pick(self.docs.len())];
            let at = if d.rewindable && !self.seqs.is_empty() && rng.pick(2) == 0 {
                DocumentPoint::At(self.seqs[rng.pick(self.seqs.len())])
            } else {
                DocumentPoint::Current
            };
            assert_eq!(
                self.mem.document(d.id, at).unwrap(),
                self.sql.document(d.id, at).unwrap()
            );
            let addr = DocumentAddress {
                kind: d.kind.clone(),
                scope: DocumentScope::Conversation {
                    conversation_id: d.conv,
                },
                key: d.key.clone(),
            };
            assert_eq!(
                self.mem.find_document(&addr, at).unwrap(),
                self.sql.find_document(&addr, at).unwrap()
            );
            let dq = DocumentQuery {
                scope: DocumentScope::Conversation {
                    conversation_id: d.conv,
                },
                kind: Some(d.kind.clone()),
                at,
            };
            assert_eq!(
                self.mem.scan_documents(&dq, 10, None).unwrap(),
                self.sql.scan_documents(&dq, 10, None).unwrap()
            );
        }
    }
}

pub fn run_differential_property_fuzzer() {
    const SEEDS: u64 = 50;
    const OPS_PER_SEED: usize = 300;
    let dir = test_tempdir();
    let mut total_ops = 0usize;

    for seed in 1..=SEEDS {
        let mut rng = Rng::new(seed);
        let mut env = FuzzEnv::new(&dir, seed);
        for step in 0..OPS_PER_SEED {
            env.counter += 1;
            match rng.pick(8) {
                0 | 1 => env.op_append_entry(&mut rng),
                2 => env.op_fork_conversation(&mut rng),
                3 => env.op_upsert_task(&mut rng),
                4 => env.op_upsert_submission(&mut rng),
                5 => env.op_document_step(&mut rng),
                6 => env.op_partial_prefix_and_refusal(&mut rng),
                _ => env.assert_parity_reads(&mut rng),
            }
            if step % 60 == 59 {
                env.reopen_sql();
                env.assert_parity_reads(&mut rng);
            }
            total_ops += 1;
        }
        assert_eq!(env.sql.integrity_check().unwrap(), vec!["ok".to_owned()]);
        env.sql.close().unwrap();
    }
    assert!(total_ops >= 12_500, "executed {total_ops} ops across {SEEDS} seeds");
}
