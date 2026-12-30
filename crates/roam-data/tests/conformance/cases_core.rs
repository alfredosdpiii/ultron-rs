use crate::conformance::{create_root, make_entry, make_pending_task, run_on_both, test_tempdir};
use durable::{
    BatchCommitResult, ConversationId, ConversationOwner, ConversationParent, ConversationQuery, ConversationRecord,
    Cursor, EntryId, EntryQuery, MemoryStorage, ROOT_CONVERSATION_ID, ScanOrder, Seq, Storage, StorageWrite,
    SubmissionId, SubmissionRecord, SubmissionStatus, SubmissionType, TaskId,
};
use roam_data::{SqliteDurableStore, SqliteOpenOptions};
use serde_json::{Value, json};

pub fn case_01_reserves_root_id() {
    run_on_both(|s| {
        assert_eq!(s.mint_id().unwrap(), 2);
        assert_eq!(
            s.commit(vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }])
            .unwrap(),
            Seq(1)
        );
        assert_eq!(
            s.conversation(ROOT_CONVERSATION_ID).unwrap(),
            Some(ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            })
        );
        let err = s
            .commit(vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }])
            .unwrap_err();
        assert!(err.message().contains("ID 1 already belongs to conversation"));
    });
}

pub fn case_02_commit_receipt_once_before_resolve() {
    let mut mem = MemoryStorage::new();
    let root = create_root(&mut mem);
    let entry_id = EntryId(mem.mint_id().unwrap());
    let mut events = Vec::new();
    let res = mem
        .commit_batches(
            vec![vec![StorageWrite::Entry {
                value: make_entry(entry_id, root),
            }]],
            &mut |idx, seq| events.push((idx, seq)),
        )
        .unwrap();
    assert_eq!(res, BatchCommitResult::Stored { stored: 1 });
    assert_eq!(events.len(), 1);
    let seq = events[0].1;
    assert_eq!(mem.entry(entry_id).unwrap().unwrap().commit_seq, seq);

    events.clear();
    let refused = mem
        .commit_batches(
            vec![vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: root,
                    parent: None,
                    owner: None,
                },
            }]],
            &mut |idx, seq| events.push((idx, seq)),
        )
        .unwrap();
    assert_eq!(refused.stored(), 0);
    assert!(events.is_empty());

    let dir = test_tempdir();
    let mut sql = SqliteDurableStore::open(&dir.path().join("c2.sqlite"), SqliteOpenOptions::normal()).unwrap();
    let root = create_root(&mut sql);
    let entry_id = EntryId(sql.mint_id().unwrap());
    let reader = sql.clone();
    let mut seen_seq = None;
    let mut observed_inside_callback = None;
    let res = sql
        .commit_batches(
            vec![vec![StorageWrite::Entry {
                value: make_entry(entry_id, root),
            }]],
            &mut |idx, seq| {
                assert_eq!(idx, 0);
                seen_seq = Some(seq);
                observed_inside_callback = reader.entry(entry_id).unwrap().map(|e| e.commit_seq);
            },
        )
        .unwrap();
    assert_eq!(res, BatchCommitResult::Stored { stored: 1 });
    assert_eq!(observed_inside_callback, seen_seq);

    let mut refused_events = 0usize;
    let refused = sql
        .commit_batches(
            vec![vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: root,
                    parent: None,
                    owner: None,
                },
            }]],
            &mut |_, _| refused_events += 1,
        )
        .unwrap();
    assert_eq!(refused.stored(), 0);
    assert_eq!(refused_events, 0);
    let next_id = EntryId(sql.mint_id().unwrap());
    let next = sql
        .commit(vec![StorageWrite::Entry {
            value: make_entry(next_id, root),
        }])
        .unwrap();
    assert!(next > seen_seq.unwrap());
}

pub fn case_03_mixed_table_atomicity_and_rollback() {
    run_on_both(|s| {
        let root = ROOT_CONVERSATION_ID;
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: root,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let conv_id = ConversationId(s.mint_id().unwrap());
        let entry_id = EntryId(s.mint_id().unwrap());
        let task_id = TaskId(s.mint_id().unwrap());
        let sub_id = SubmissionId(s.mint_id().unwrap());

        let seq = s
            .commit(vec![
                StorageWrite::Conversation {
                    value: ConversationRecord {
                        id: conv_id,
                        parent: None,
                        owner: None,
                    },
                },
                StorageWrite::Entry {
                    value: make_entry(entry_id, conv_id),
                },
                StorageWrite::Task {
                    value: make_pending_task(task_id, conv_id, "ready"),
                },
                StorageWrite::Submission {
                    value: SubmissionRecord {
                        id: sub_id,
                        conversation_id: conv_id,
                        request_id: Some("req-1".to_owned()),
                        kind: SubmissionType::Input,
                        status: SubmissionStatus::Queued,
                        entry: None,
                        answer: None,
                        reason: None,
                        detail: None,
                    },
                },
            ])
            .unwrap();
        assert_eq!(s.entry(entry_id).unwrap().unwrap().commit_seq, seq);
        assert!(s.task(task_id).unwrap().is_some());
        assert!(s.submission(sub_id).unwrap().is_some());

        let rollback_entry = EntryId(s.mint_id().unwrap());
        let rollback_task = TaskId(s.mint_id().unwrap());
        let rollback_sub = SubmissionId(s.mint_id().unwrap());
        let err = s
            .commit(vec![
                StorageWrite::Entry {
                    value: make_entry(rollback_entry, conv_id),
                },
                StorageWrite::Task {
                    value: make_pending_task(rollback_task, conv_id, "nope"),
                },
                StorageWrite::Submission {
                    value: SubmissionRecord {
                        id: rollback_sub,
                        conversation_id: conv_id,
                        request_id: Some("req-rollback".to_owned()),
                        kind: SubmissionType::Input,
                        status: SubmissionStatus::Queued,
                        entry: None,
                        answer: None,
                        reason: None,
                        detail: None,
                    },
                },
                StorageWrite::Conversation {
                    value: ConversationRecord {
                        id: root,
                        parent: None,
                        owner: None,
                    },
                },
            ])
            .unwrap_err();
        assert!(err.message().contains("ID 1 already belongs to conversation"));
        assert!(s.entry(rollback_entry).unwrap().is_none());
        assert!(s.task(rollback_task).unwrap().is_none());
        assert!(s.submission(rollback_sub).unwrap().is_none());
        assert!(s.submission_by_request(conv_id, "req-rollback").unwrap().is_none());
    });
}

pub fn case_04_detaches_writes_and_reads() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let entry_id = EntryId(s.mint_id().unwrap());
        let mut entry = make_entry(entry_id, ROOT_CONVERSATION_ID);
        entry.data = Some(json!({ "nested": { "value": 1 } }));
        s.commit(vec![StorageWrite::Entry { value: entry.clone() }]).unwrap();
        entry.data = Some(json!({ "nested": { "value": 999 } }));

        let mut read1 = s.entry(entry_id).unwrap().unwrap().entry;
        assert_eq!(read1.data, Some(json!({ "nested": { "value": 1 } })));
        read1.data = Some(json!({ "mutated": true }));
        let read2 = s.entry(entry_id).unwrap().unwrap().entry;
        assert_eq!(read2.data, Some(json!({ "nested": { "value": 1 } })));
    });
}

pub fn case_05_prototype_like_json_keys() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let entry_id = EntryId(s.mint_id().unwrap());
        let payload: Value = serde_json::from_str(
            r#"{"__proto__":{"polluted":true},"constructor":{"name":"custom"},"prototype":{"ok":1}}"#,
        )
        .unwrap();
        let mut entry = make_entry(entry_id, ROOT_CONVERSATION_ID);
        entry.data = Some(payload.clone());
        s.commit(vec![StorageWrite::Entry { value: entry }]).unwrap();
        let read = s.entry(entry_id).unwrap().unwrap().entry;
        assert_eq!(read.data, Some(payload));
    });
}

pub fn case_06_entries_out_of_id_order() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let e1 = EntryId(s.mint_id().unwrap());
        let e2 = EntryId(s.mint_id().unwrap());
        let e3 = EntryId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::Entry {
            value: make_entry(e3, ROOT_CONVERSATION_ID),
        }])
        .unwrap();
        s.commit(vec![StorageWrite::Entry {
            value: make_entry(e1, ROOT_CONVERSATION_ID),
        }])
        .unwrap();
        s.commit(vec![StorageWrite::Entry {
            value: make_entry(e2, ROOT_CONVERSATION_ID),
        }])
        .unwrap();
        let page = s
            .scan_entries(
                &EntryQuery {
                    conversation_id: ROOT_CONVERSATION_ID,
                    min_entry_id: None,
                    max_entry_id: None,
                    order: None,
                },
                10,
                None,
            )
            .unwrap();
        let ids: Vec<EntryId> = page.items.into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![e3, e2, e1]);
    });
}

pub fn case_07_entry_cursor_below_last_after_newer_commit() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let e1 = EntryId(s.mint_id().unwrap());
        let e2 = EntryId(s.mint_id().unwrap());
        let e3 = EntryId(s.mint_id().unwrap());
        s.commit(vec![
            StorageWrite::Entry {
                value: make_entry(e1, ROOT_CONVERSATION_ID),
            },
            StorageWrite::Entry {
                value: make_entry(e2, ROOT_CONVERSATION_ID),
            },
            StorageWrite::Entry {
                value: make_entry(e3, ROOT_CONVERSATION_ID),
            },
        ])
        .unwrap();
        let query = EntryQuery {
            conversation_id: ROOT_CONVERSATION_ID,
            min_entry_id: None,
            max_entry_id: None,
            order: Some(ScanOrder::Descending),
        };
        let p1 = s.scan_entries(&query, 2, None).unwrap();
        assert_eq!(p1.items.iter().map(|e| e.id).collect::<Vec<_>>(), vec![e3, e2]);
        let cursor = p1.next.expect("cursor");

        let e4 = EntryId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::Entry {
            value: make_entry(e4, ROOT_CONVERSATION_ID),
        }])
        .unwrap();

        let p2 = s.scan_entries(&query, 2, Some(&cursor)).unwrap();
        assert_eq!(p2.items.iter().map(|e| e.id).collect::<Vec<_>>(), vec![e1]);
        assert!(p2.next.is_none());
    });
}

pub fn case_08_paginates_conversations_ascending() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let mut expected = vec![ROOT_CONVERSATION_ID];
        for _ in 0..4 {
            let id = ConversationId(s.mint_id().unwrap());
            expected.push(id);
            s.commit(vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id,
                    parent: None,
                    owner: None,
                },
            }])
            .unwrap();
        }
        let mut got = Vec::new();
        let mut cursor: Option<Cursor> = None;
        loop {
            let page = s
                .scan_conversations(&ConversationQuery::default(), 2, cursor.as_ref())
                .unwrap();
            got.extend(page.items.into_iter().map(|c| c.id));
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        assert_eq!(got, expected);
    });
}

pub fn case_09_filters_conversations_by_owner_edges() {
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
        let c1 = ConversationId(s.mint_id().unwrap());
        let c2 = ConversationId(s.mint_id().unwrap());
        let c3 = ConversationId(s.mint_id().unwrap());
        s.commit(vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: c1,
                    parent: None,
                    owner: Some(ConversationOwner {
                        conversation_id: ROOT_CONVERSATION_ID,
                        task_id: t1,
                    }),
                },
            },
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: c2,
                    parent: None,
                    owner: Some(ConversationOwner {
                        conversation_id: ROOT_CONVERSATION_ID,
                        task_id: t2,
                    }),
                },
            },
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: c3,
                    parent: None,
                    owner: Some(ConversationOwner {
                        conversation_id: c1,
                        task_id: t1,
                    }),
                },
            },
        ])
        .unwrap();

        let by_root = s
            .scan_conversations(
                &ConversationQuery {
                    owner_conversation_id: Some(ROOT_CONVERSATION_ID),
                    owner_task_id: None,
                    order: None,
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(by_root.items.iter().map(|c| c.id).collect::<Vec<_>>(), vec![c1, c2]);

        let by_task = s
            .scan_conversations(
                &ConversationQuery {
                    owner_conversation_id: None,
                    owner_task_id: Some(t1),
                    order: None,
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(by_task.items.iter().map(|c| c.id).collect::<Vec<_>>(), vec![c1, c3]);

        let by_both = s
            .scan_conversations(
                &ConversationQuery {
                    owner_conversation_id: Some(ROOT_CONVERSATION_ID),
                    owner_task_id: Some(t1),
                    order: None,
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(by_both.items.iter().map(|c| c.id).collect::<Vec<_>>(), vec![c1]);
    });
}

pub fn case_10_deep_fork_history_and_head_markers() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let r1 = EntryId(s.mint_id().unwrap());
        let r2 = EntryId(s.mint_id().unwrap());
        let r3 = EntryId(s.mint_id().unwrap());
        let mut r2_head = make_entry(r2, ROOT_CONVERSATION_ID);
        r2_head.head = Some(r1);
        s.commit(vec![
            StorageWrite::Entry {
                value: make_entry(r1, ROOT_CONVERSATION_ID),
            },
            StorageWrite::Entry { value: r2_head },
            StorageWrite::Entry {
                value: make_entry(r3, ROOT_CONVERSATION_ID),
            },
        ])
        .unwrap();

        let f1 = ConversationId(s.mint_id().unwrap());
        let f1_e1 = EntryId(s.mint_id().unwrap());
        let f1_e2 = EntryId(s.mint_id().unwrap());
        s.commit(vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: f1,
                    parent: Some(ConversationParent {
                        conversation_id: ROOT_CONVERSATION_ID,
                        at: r2,
                    }),
                    owner: None,
                },
            },
            StorageWrite::Entry {
                value: make_entry(f1_e1, f1),
            },
            StorageWrite::Entry {
                value: make_entry(f1_e2, f1),
            },
        ])
        .unwrap();

        let f2 = ConversationId(s.mint_id().unwrap());
        let f2_e1 = EntryId(s.mint_id().unwrap());
        s.commit(vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: f2,
                    parent: Some(ConversationParent {
                        conversation_id: f1,
                        at: f1_e1,
                    }),
                    owner: None,
                },
            },
            StorageWrite::Entry {
                value: make_entry(f2_e1, f2),
            },
        ])
        .unwrap();

        let desc = s
            .scan_entries(
                &EntryQuery {
                    conversation_id: f2,
                    min_entry_id: None,
                    max_entry_id: None,
                    order: Some(ScanOrder::Descending),
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(
            desc.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![f2_e1, f1_e1, r2, r1]
        );

        let asc = s
            .scan_entries(
                &EntryQuery {
                    conversation_id: f2,
                    min_entry_id: None,
                    max_entry_id: None,
                    order: Some(ScanOrder::Ascending),
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(
            asc.items.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![r1, r2, f1_e1, f2_e1]
        );

        assert!(s.visible_entry(f2, r3).unwrap().is_none());
        assert!(s.visible_entry(f2, f1_e2).unwrap().is_none());
        assert!(s.visible_entry(f2, r2).unwrap().is_some());
        assert_eq!(s.find_latest_head_marker(f2, None).unwrap().unwrap().id, r2);
        assert!(s.find_latest_head_marker(f2, Some(r1)).unwrap().is_none());
    });
}

pub fn case_11_bidirectional_scan_and_cursor_order_check() {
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
        let c3 = ConversationId(s.mint_id().unwrap());
        s.commit(vec![
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: c2,
                    parent: None,
                    owner: None,
                },
            },
            StorageWrite::Conversation {
                value: ConversationRecord {
                    id: c3,
                    parent: None,
                    owner: None,
                },
            },
        ])
        .unwrap();

        let p1 = s
            .scan_conversations(
                &ConversationQuery {
                    owner_conversation_id: None,
                    owner_task_id: None,
                    order: Some(ScanOrder::Descending),
                },
                2,
                None,
            )
            .unwrap();
        assert_eq!(p1.items.iter().map(|c| c.id).collect::<Vec<_>>(), vec![c3, c2]);
        let cursor = p1.next.unwrap();

        let p2 = s
            .scan_conversations(&ConversationQuery::default(), 2, Some(&cursor))
            .unwrap();
        assert_eq!(
            p2.items.iter().map(|c| c.id).collect::<Vec<_>>(),
            vec![ROOT_CONVERSATION_ID]
        );

        let err = s
            .scan_conversations(
                &ConversationQuery {
                    owner_conversation_id: None,
                    owner_task_id: None,
                    order: Some(ScanOrder::Ascending),
                },
                2,
                Some(&cursor),
            )
            .unwrap_err();
        assert_eq!(err.name(), "StorageRequestError");
        assert!(err.message().contains("continues a descending scan"));
    });
}
