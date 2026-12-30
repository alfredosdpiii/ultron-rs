use crate::conformance::{json_obj, make_entry, make_pending_task, run_on_both};
use durable::{
    ConversationId, ConversationRecord, EntryId, JoinPolicy, ROOT_CONVERSATION_ID, SignalKey, StorageWrite,
    SubmissionId, SubmissionQuery, SubmissionRecord, SubmissionStatus, SubmissionType, TaskId, TaskOutcome, TaskQuery,
    TaskRecord, TaskState, TaskStatus, WakeReason,
};
use serde_json::json;

pub fn case_12_task_replacement_and_filtered_scans() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let t1 = TaskId(s.mint_id().unwrap());
        let t2 = TaskId(s.mint_id().unwrap());
        let mut r1 = make_pending_task(t1, ROOT_CONVERSATION_ID, "p1");
        r1.background = true;
        let mut r2 = make_pending_task(t2, ROOT_CONVERSATION_ID, "p2");
        r2.kind = "other.task".to_owned();
        r2.abort_requested = true;
        s.commit(vec![
            StorageWrite::Task { value: r1.clone() },
            StorageWrite::Task { value: r2.clone() },
        ])
        .unwrap();

        let bg = s
            .scan_tasks(
                &TaskQuery {
                    background: Some(true),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(bg.items, vec![r1.clone()]);

        let aborted = s
            .scan_tasks(
                &TaskQuery {
                    abort_requested: Some(true),
                    kind: Some("other.task".to_owned()),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(aborted.items, vec![r2]);

        let mut updated = r1;
        updated.state = TaskState::Running {
            checkpoint: json!({ "phase": "running" }),
        };
        updated.background = false;
        s.commit(vec![StorageWrite::Task { value: updated.clone() }]).unwrap();
        assert_eq!(s.task(t1).unwrap(), Some(updated));
        assert!(
            s.scan_tasks(
                &TaskQuery {
                    background: Some(true),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items
            .is_empty()
        );
    });
}

pub fn case_13_owners_and_waiting_completing_scans() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let owner_id = TaskId(s.mint_id().unwrap());
        let child_id = TaskId(s.mint_id().unwrap());
        let mut owner = make_pending_task(owner_id, ROOT_CONVERSATION_ID, "wait");
        owner.state = TaskState::Waiting {
            checkpoint: json!({ "phase": "wait" }),
            on: vec![child_id],
            policy: JoinPolicy::FailFast,
        };
        let mut child = make_pending_task(child_id, ROOT_CONVERSATION_ID, "done");
        child.owner = Some(owner_id);
        child.state = TaskState::Completing {
            outcome: TaskOutcome::Completed {
                result: json!({ "ok": true }),
            },
        };
        s.commit(vec![
            StorageWrite::Task { value: owner.clone() },
            StorageWrite::Task { value: child.clone() },
        ])
        .unwrap();
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Waiting),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![owner]
        );
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Completing),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![child]
        );
    });
}

pub fn case_14_stores_and_scans_sleeping_tasks() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let sleeping_id = TaskId(s.mint_id().unwrap());
        let mut sleeping = make_pending_task(sleeping_id, ROOT_CONVERSATION_ID, "next");
        sleeping.state = TaskState::Sleeping {
            checkpoint: json!({ "phase": "next" }),
            until: Some(61_000),
            signals: None,
        };
        sleeping.memos = Some(json_obj(json!({ "kept": true })));
        s.commit(vec![StorageWrite::Task {
            value: sleeping.clone(),
        }])
        .unwrap();
        assert_eq!(s.task(sleeping_id).unwrap(), Some(sleeping.clone()));
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Sleeping),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![sleeping.clone()]
        );

        let mut running = sleeping;
        running.state = TaskState::Running {
            checkpoint: json!({ "phase": "next" }),
        };
        s.commit(vec![StorageWrite::Task { value: running.clone() }]).unwrap();
        assert!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Sleeping),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items
            .is_empty()
        );
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Running),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![running]
        );
    });
}

pub fn case_15_round_trips_signals_any_waits_and_wakes() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let ids: Vec<TaskId> = (0..5).map(|_| TaskId(s.mint_id().unwrap())).collect();
        let signals = vec![SignalKey {
            signal: "app.answer".to_owned(),
            key: "a".to_owned(),
        }];
        let memos = json_obj(json!({ "pi.signal.app.answer/a": { "version": 1, "value": { "text": "yes" } } }));

        let mut t0 = make_pending_task(ids[0], ROOT_CONVERSATION_ID, "next");
        t0.state = TaskState::Sleeping {
            checkpoint: json!({ "phase": "next" }),
            until: None,
            signals: Some(signals.clone()),
        };
        let mut t1 = make_pending_task(ids[1], ROOT_CONVERSATION_ID, "next");
        t1.state = TaskState::Sleeping {
            checkpoint: json!({ "phase": "next" }),
            until: Some(61_000),
            signals: Some(signals),
        };
        t1.memos = Some(memos);
        let mut t2 = make_pending_task(ids[2], ROOT_CONVERSATION_ID, "next");
        t2.state = TaskState::Waiting {
            checkpoint: json!({ "phase": "next" }),
            on: vec![ids[0], ids[1]],
            policy: JoinPolicy::Any,
        };
        let mut t3 = make_pending_task(ids[3], ROOT_CONVERSATION_ID, "next");
        t3.state = TaskState::PendingWoken {
            checkpoint: json!({ "phase": "next" }),
            wake: WakeReason::Tasks { ended: vec![ids[0]] },
        };
        let mut t4 = make_pending_task(ids[4], ROOT_CONVERSATION_ID, "next");
        t4.state = TaskState::RunningWoken {
            checkpoint: json!({ "phase": "next" }),
            wake: WakeReason::Signal {
                signal: "app.answer".to_owned(),
                key: "a".to_owned(),
            },
        };

        let tasks: Vec<TaskRecord> = vec![t0.clone(), t1.clone(), t2.clone(), t3, t4];
        s.commit(
            tasks
                .iter()
                .cloned()
                .map(|value| StorageWrite::Task { value })
                .collect(),
        )
        .unwrap();
        for task in &tasks {
            assert_eq!(s.task(task.id).unwrap(), Some(task.clone()));
        }
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Sleeping),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![t0, t1]
        );
        assert_eq!(
            s.scan_tasks(
                &TaskQuery {
                    status: Some(TaskStatus::Waiting),
                    ..TaskQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![t2]
        );
    });
}

pub fn case_16_submission_request_id_per_conversation() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let c2 = ConversationId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: c2,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let s1 = SubmissionId(s.mint_id().unwrap());
        let s2 = SubmissionId(s.mint_id().unwrap());
        let rec1 = SubmissionRecord {
            id: s1,
            conversation_id: ROOT_CONVERSATION_ID,
            request_id: Some("dup-req".to_owned()),
            kind: SubmissionType::Input,
            status: SubmissionStatus::Queued,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        };
        let rec2 = SubmissionRecord {
            id: s2,
            conversation_id: c2,
            request_id: Some("dup-req".to_owned()),
            kind: SubmissionType::Input,
            status: SubmissionStatus::Queued,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        };
        s.commit(vec![
            StorageWrite::Submission { value: rec1.clone() },
            StorageWrite::Submission { value: rec2.clone() },
        ])
        .unwrap();
        assert_eq!(
            s.submission_by_request(ROOT_CONVERSATION_ID, "dup-req").unwrap(),
            Some(rec1.clone())
        );
        assert_eq!(s.submission_by_request(c2, "dup-req").unwrap(), Some(rec2));

        let entry_id = EntryId(s.mint_id().unwrap());
        let placed = SubmissionRecord {
            status: SubmissionStatus::Placed,
            entry: Some(entry_id),
            ..rec1
        };
        s.commit(vec![
            StorageWrite::Entry {
                value: make_entry(entry_id, ROOT_CONVERSATION_ID),
            },
            StorageWrite::Submission { value: placed.clone() },
        ])
        .unwrap();
        assert_eq!(
            s.submission_by_request(ROOT_CONVERSATION_ID, "dup-req").unwrap(),
            Some(placed)
        );
    });
}

pub fn case_17_passive_write_submissions() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let sub_id = SubmissionId(s.mint_id().unwrap());
        let entry_id = EntryId(s.mint_id().unwrap());
        let queued = SubmissionRecord {
            id: sub_id,
            conversation_id: ROOT_CONVERSATION_ID,
            request_id: Some("write-1".to_owned()),
            kind: SubmissionType::Write,
            status: SubmissionStatus::Queued,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        };
        s.commit(vec![StorageWrite::Submission { value: queued.clone() }])
            .unwrap();
        let done = SubmissionRecord {
            status: SubmissionStatus::Done,
            entry: Some(entry_id),
            ..queued
        };
        s.commit(vec![StorageWrite::Submission { value: done.clone() }])
            .unwrap();
        assert_eq!(s.submission(sub_id).unwrap(), Some(done.clone()));
        assert_eq!(
            s.scan_submissions(
                &SubmissionQuery {
                    status: Some(SubmissionStatus::Done),
                    ..SubmissionQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![done]
        );
    });
}

pub fn case_18_continue_submissions() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let done_id = SubmissionId(s.mint_id().unwrap());
        let failed_id = SubmissionId(s.mint_id().unwrap());
        let placed_done = SubmissionRecord {
            id: done_id,
            conversation_id: ROOT_CONVERSATION_ID,
            request_id: Some("continue-done".to_owned()),
            kind: SubmissionType::Continue,
            status: SubmissionStatus::Placed,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        };
        let placed_failed = SubmissionRecord {
            id: failed_id,
            conversation_id: ROOT_CONVERSATION_ID,
            request_id: Some("continue-failed".to_owned()),
            kind: SubmissionType::Continue,
            status: SubmissionStatus::Placed,
            entry: None,
            answer: None,
            reason: None,
            detail: None,
        };
        s.commit(vec![
            StorageWrite::Submission {
                value: placed_done.clone(),
            },
            StorageWrite::Submission {
                value: placed_failed.clone(),
            },
        ])
        .unwrap();
        assert_eq!(s.submission(done_id).unwrap(), Some(placed_done.clone()));
        assert_eq!(
            s.scan_submissions(
                &SubmissionQuery {
                    status: Some(SubmissionStatus::Placed),
                    ..SubmissionQuery::default()
                },
                10,
                None,
            )
            .unwrap()
            .items,
            vec![placed_done.clone(), placed_failed.clone()]
        );

        let answer_id = EntryId(s.mint_id().unwrap());
        let done = SubmissionRecord {
            status: SubmissionStatus::Done,
            answer: Some(answer_id),
            ..placed_done
        };
        let unanswered = SubmissionRecord {
            status: SubmissionStatus::Unanswered,
            reason: Some("nothing_to_answer".to_owned()),
            ..placed_failed
        };
        s.commit(vec![
            StorageWrite::Submission { value: done.clone() },
            StorageWrite::Submission {
                value: unanswered.clone(),
            },
        ])
        .unwrap();
        assert_eq!(s.submission(done_id).unwrap(), Some(done.clone()));
        assert_eq!(
            s.submission_by_request(ROOT_CONVERSATION_ID, "continue-done").unwrap(),
            Some(done)
        );
        assert_eq!(s.submission(failed_id).unwrap(), Some(unanswered.clone()));
        assert_eq!(
            s.submission_by_request(ROOT_CONVERSATION_ID, "continue-failed")
                .unwrap(),
            Some(unanswered)
        );
    });
}
