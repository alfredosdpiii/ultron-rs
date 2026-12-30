use crate::conformance::{
    base_content, delta_content, doc_create, json_obj, make_entry, make_pending_task, run_on_both,
};
use durable::{
    BatchCommitResult, ConversationId, ConversationRecord, DocumentCopySource, DocumentFork, DocumentHistory,
    DocumentId, DocumentPoint, DocumentScope, EntryId, MAX_SAFE_ID, ROOT_CONVERSATION_ID, Seq, StorageWrite, TaskId,
    TaskQuery,
};
use serde_json::json;

pub fn case_27_global_id_namespace_and_exhaustion() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let id = s.mint_id().unwrap();
        s.commit(vec![StorageWrite::Task {
            value: make_pending_task(TaskId(id), ROOT_CONVERSATION_ID, "p"),
        }])
        .unwrap();
        let err = s
            .commit(vec![StorageWrite::Entry {
                value: make_entry(EntryId(id), ROOT_CONVERSATION_ID),
            }])
            .unwrap_err();
        assert!(err.message().contains("already belongs to task"));

        s.commit(vec![StorageWrite::Entry {
            value: make_entry(EntryId(MAX_SAFE_ID), ROOT_CONVERSATION_ID),
        }])
        .unwrap();
        let exhaust = s.mint_id().unwrap_err();
        assert!(exhaust.message().contains("exhausted"));
    });
}

pub fn case_28_multi_batch_ordered_commits_with_seqs() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let first_id = EntryId(s.mint_id().unwrap());
        let last_id = EntryId(s.mint_id().unwrap());
        let doc_id = DocumentId(s.mint_id().unwrap());
        let mut receipts: Vec<(usize, Seq)> = Vec::new();
        let res = s
            .commit_batches(
                vec![
                    vec![
                        StorageWrite::Entry {
                            value: make_entry(first_id, ROOT_CONVERSATION_ID),
                        },
                        StorageWrite::DocumentCreate {
                            record: doc_create(
                                doc_id,
                                "batch.doc",
                                DocumentScope::Conversation {
                                    conversation_id: ROOT_CONVERSATION_ID,
                                },
                                None,
                                Some(DocumentHistory::Latest),
                                Some(DocumentFork::Initial),
                            ),
                            content: base_content(1, json!({ "count": 1 })),
                        },
                    ],
                    vec![StorageWrite::DocumentChange {
                        id: doc_id,
                        content: delta_content(1, json!([["s", ["count"], 2]])),
                    }],
                    vec![StorageWrite::Entry {
                        value: make_entry(last_id, ROOT_CONVERSATION_ID),
                    }],
                ],
                &mut |idx, seq| receipts.push((idx, seq)),
            )
            .unwrap();
        assert_eq!(res, BatchCommitResult::Stored { stored: 3 });
        assert_eq!(receipts.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert!(receipts[1].1 > receipts[0].1);
        assert!(receipts[2].1 > receipts[1].1);
        assert_eq!(s.entry(first_id).unwrap().unwrap().commit_seq, receipts[0].1);
        assert_eq!(s.entry(last_id).unwrap().unwrap().commit_seq, receipts[2].1);
        assert_eq!(
            s.document(doc_id, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "count": 2 }))
        );
        let next_id = EntryId(s.mint_id().unwrap());
        let next = s
            .commit(vec![StorageWrite::Entry {
                value: make_entry(next_id, ROOT_CONVERSATION_ID),
            }])
            .unwrap();
        assert!(next > receipts[2].1);
    });
}

pub fn case_29_multi_batch_partial_prefix_before_first_refused() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let first_id = EntryId(s.mint_id().unwrap());
        let after_id = EntryId(s.mint_id().unwrap());
        let task_id = TaskId(s.mint_id().unwrap());
        let mut receipts = Vec::new();
        let res = s
            .commit_batches(
                vec![
                    vec![StorageWrite::Entry {
                        value: make_entry(first_id, ROOT_CONVERSATION_ID),
                    }],
                    vec![
                        StorageWrite::Task {
                            value: make_pending_task(task_id, ROOT_CONVERSATION_ID, "refused"),
                        },
                        StorageWrite::Entry {
                            value: make_entry(first_id, ROOT_CONVERSATION_ID),
                        },
                    ],
                    vec![StorageWrite::Entry {
                        value: make_entry(after_id, ROOT_CONVERSATION_ID),
                    }],
                ],
                &mut |idx, _| receipts.push(idx),
            )
            .unwrap();
        match res {
            BatchCommitResult::Refused { stored, error } => {
                assert_eq!(stored, 1);
                assert_eq!(error.message(), format!("ID {} already belongs to entry", first_id.0));
            }
            other => panic!("expected Refused, got {other:?}"),
        }
        assert_eq!(receipts, vec![0]);
        assert!(s.entry(first_id).unwrap().is_some());
        assert!(s.entry(after_id).unwrap().is_none());
        assert!(s.scan_tasks(&TaskQuery::default(), 10, None).unwrap().items.is_empty());

        let refused_first = s
            .commit_batches(
                vec![vec![StorageWrite::Conversation {
                    value: ConversationRecord {
                        id: ROOT_CONVERSATION_ID,
                        parent: None,
                        owner: None,
                    },
                }]],
                &mut |idx, _| receipts.push(idx),
            )
            .unwrap();
        assert_eq!(refused_first.stored(), 0);
        assert_eq!(receipts, vec![0]);

        s.commit(vec![StorageWrite::Entry {
            value: make_entry(after_id, ROOT_CONVERSATION_ID),
        }])
        .unwrap();
        assert!(s.entry(after_id).unwrap().is_some());
    });
}

pub fn case_30_refuses_later_malformed_batch_keeping_prefix() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let doc_id = DocumentId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::DocumentCreate {
            record: doc_create(doc_id, "staged", DocumentScope::Session, None, None, None),
            content: base_content(1, json!({ "n": 1 })),
        }])
        .unwrap();
        let first_id = EntryId(s.mint_id().unwrap());
        let second_id = EntryId(s.mint_id().unwrap());
        let after_id = EntryId(s.mint_id().unwrap());
        let mut receipts = Vec::new();
        let res = s
            .commit_batches(
                vec![
                    vec![StorageWrite::Entry {
                        value: make_entry(first_id, ROOT_CONVERSATION_ID),
                    }],
                    vec![
                        StorageWrite::Entry {
                            value: make_entry(second_id, ROOT_CONVERSATION_ID),
                        },
                        StorageWrite::DocumentRetire { id: doc_id },
                        StorageWrite::DocumentRetire { id: doc_id },
                    ],
                    vec![StorageWrite::Entry {
                        value: make_entry(after_id, ROOT_CONVERSATION_ID),
                    }],
                ],
                &mut |idx, _| receipts.push(idx),
            )
            .unwrap();
        assert_eq!(res.stored(), 1);
        assert!(matches!(res, BatchCommitResult::Refused { .. }));
        assert_eq!(receipts, vec![0]);
        assert!(s.entry(first_id).unwrap().is_some());
        assert!(s.entry(second_id).unwrap().is_none());
        assert!(s.entry(after_id).unwrap().is_none());
        assert_eq!(
            s.document(doc_id, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "n": 1 }))
        );
    });
}

pub fn case_31_resolves_batched_copy_against_earlier_batches() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let child_id = ConversationId(s.mint_id().unwrap());
        let src_id = DocumentId(s.mint_id().unwrap());
        let copy_id = DocumentId(s.mint_id().unwrap());
        let rec = |id, cid| {
            doc_create(
                id,
                "batch.copy",
                DocumentScope::Conversation { conversation_id: cid },
                None,
                Some(DocumentHistory::Rewindable),
                Some(DocumentFork::AsOf),
            )
        };
        let mut seqs = Vec::new();
        let res = s
            .commit_batches(
                vec![
                    vec![StorageWrite::DocumentCreate {
                        record: rec(src_id, ROOT_CONVERSATION_ID),
                        content: base_content(1, json!({ "count": 1 })),
                    }],
                    vec![StorageWrite::DocumentChange {
                        id: src_id,
                        content: delta_content(1, json!([["s", ["count"], 2]])),
                    }],
                    vec![
                        StorageWrite::Conversation {
                            value: ConversationRecord {
                                id: child_id,
                                parent: None,
                                owner: None,
                            },
                        },
                        StorageWrite::DocumentCopy {
                            record: rec(copy_id, child_id),
                            source: DocumentCopySource {
                                id: src_id,
                                at: DocumentPoint::Current,
                            },
                        },
                    ],
                ],
                &mut |_, seq| seqs.push(seq),
            )
            .unwrap();
        assert_eq!(res, BatchCommitResult::Stored { stored: 3 });
        assert_eq!(
            s.document(copy_id, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "count": 2 }))
        );
        assert_eq!(
            s.document(src_id, DocumentPoint::At(seqs[0])).unwrap().unwrap().value,
            json_obj(json!({ "count": 1 }))
        );

        let later_id = ConversationId(s.mint_id().unwrap());
        let later_copy = DocumentId(s.mint_id().unwrap());
        let refused = s
            .commit_batches(
                vec![vec![
                    StorageWrite::Conversation {
                        value: ConversationRecord {
                            id: later_id,
                            parent: None,
                            owner: None,
                        },
                    },
                    StorageWrite::DocumentCopy {
                        record: rec(later_copy, later_id),
                        source: DocumentCopySource {
                            id: src_id,
                            at: DocumentPoint::Current,
                        },
                    },
                    StorageWrite::DocumentChange {
                        id: src_id,
                        content: delta_content(1, json!([["s", ["count"], 3]])),
                    },
                ]],
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(refused.stored(), 0);
        assert!(matches!(refused, BatchCommitResult::Refused { .. }));
        assert!(s.conversation(later_id).unwrap().is_none());
        assert_eq!(
            s.document(src_id, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "count": 2 }))
        );
    });
}

pub fn case_32_rejects_every_operation_after_close() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        s.close().unwrap();
        assert!(
            s.conversation(ROOT_CONVERSATION_ID)
                .unwrap_err()
                .message()
                .contains("closed")
        );
        assert!(
            s.commit(vec![StorageWrite::Conversation {
                value: ConversationRecord {
                    id: ROOT_CONVERSATION_ID,
                    parent: None,
                    owner: None,
                },
            }])
            .unwrap_err()
            .message()
            .contains("closed")
        );
        assert!(s.mint_id().unwrap_err().message().contains("closed"));
        assert!(
            s.commit_batches(vec![], &mut |_, _| {})
                .unwrap_err()
                .message()
                .contains("closed")
        );
    });
}
