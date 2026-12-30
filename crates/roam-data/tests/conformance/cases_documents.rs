use crate::conformance::{
    base_content, delta_content, doc_create, json_obj, make_entry, make_pending_task, run_on_both,
};
use durable::{
    ConversationId, ConversationRecord, DocumentAddress, DocumentCopySource, DocumentFork, DocumentHistory, DocumentId,
    DocumentPoint, DocumentQuery, DocumentScope, EntryId, ROOT_CONVERSATION_ID, Seq, StorageWrite, TaskId,
};
use serde_json::json;

pub fn case_19_rewindable_docs_and_half_open_incarnations() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let d1 = DocumentId(s.mint_id().unwrap());
        let scope = DocumentScope::Conversation {
            conversation_id: ROOT_CONVERSATION_ID,
        };
        let seq1 = s
            .commit(vec![StorageWrite::DocumentCreate {
                record: doc_create(
                    d1,
                    "doc.state",
                    scope,
                    Some("k"),
                    Some(DocumentHistory::Rewindable),
                    Some(DocumentFork::AsOf),
                ),
                content: base_content(1, json!({ "n": 1 })),
            }])
            .unwrap();
        let seq2 = s
            .commit(vec![StorageWrite::DocumentChange {
                id: d1,
                content: delta_content(1, json!([["s", ["n"], 2]])),
            }])
            .unwrap();
        let d2 = DocumentId(s.mint_id().unwrap());
        let seq3 = s
            .commit(vec![
                StorageWrite::DocumentRetire { id: d1 },
                StorageWrite::DocumentCreate {
                    record: doc_create(
                        d2,
                        "doc.state",
                        scope,
                        Some("k"),
                        Some(DocumentHistory::Rewindable),
                        Some(DocumentFork::AsOf),
                    ),
                    content: base_content(1, json!({ "n": 100 })),
                },
            ])
            .unwrap();

        assert!(s.document(d1, DocumentPoint::At(Seq(seq1.0 - 1))).unwrap().is_none());
        assert_eq!(
            s.document(d1, DocumentPoint::At(seq1)).unwrap().unwrap().value,
            json_obj(json!({ "n": 1 }))
        );
        let at_seq2 = s.document(d1, DocumentPoint::At(seq2)).unwrap().unwrap();
        assert_eq!(at_seq2.value, json_obj(json!({ "n": 2 })));
        assert_eq!(at_seq2.deltas_since_base, 1);
        assert!(s.document(d1, DocumentPoint::At(seq3)).unwrap().is_none());
        assert!(s.document(d1, DocumentPoint::Current).unwrap().is_none());

        let addr = DocumentAddress {
            kind: "doc.state".to_owned(),
            scope,
            key: Some("k".to_owned()),
        };
        assert_eq!(
            s.find_document(&addr, DocumentPoint::At(seq2))
                .unwrap()
                .unwrap()
                .identity
                .id,
            d1
        );
        assert_eq!(
            s.find_document(&addr, DocumentPoint::At(seq3))
                .unwrap()
                .unwrap()
                .identity
                .id,
            d2
        );
        assert_eq!(
            s.find_document(&addr, DocumentPoint::Current)
                .unwrap()
                .unwrap()
                .identity
                .id,
            d2
        );
        assert_eq!(
            s.document(d2, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "n": 100 }))
        );
    });
}

pub fn case_20_long_document_tails_and_root_replacement() {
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
        let scope = DocumentScope::Conversation {
            conversation_id: ROOT_CONVERSATION_ID,
        };
        let mut seqs = Vec::new();
        seqs.push(
            s.commit(vec![StorageWrite::DocumentCreate {
                record: doc_create(
                    doc_id,
                    "doc.tail",
                    scope,
                    None,
                    Some(DocumentHistory::Rewindable),
                    Some(DocumentFork::AsOf),
                ),
                content: base_content(1, json!({ "step": 0 })),
            }])
            .unwrap(),
        );
        for step in 1..=25u64 {
            let ops = if step == 12 {
                json!([["r", { "step": 12, "replaced": true }]])
            } else {
                json!([["s", ["step"], step]])
            };
            seqs.push(
                s.commit(vec![StorageWrite::DocumentChange {
                    id: doc_id,
                    content: delta_content(1, ops),
                }])
                .unwrap(),
            );
        }
        let mid = s.document(doc_id, DocumentPoint::At(seqs[12])).unwrap().unwrap();
        assert_eq!(mid.value, json_obj(json!({ "step": 12, "replaced": true })));
        assert_eq!(mid.deltas_since_base, 12);
        let cur = s.document(doc_id, DocumentPoint::Current).unwrap().unwrap();
        assert_eq!(cur.value, json_obj(json!({ "step": 25, "replaced": true })));
        assert_eq!(cur.deltas_since_base, 25);
    });
}

pub fn case_21_copies_stored_bases_and_rejects_ambiguous_sources() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let child = ConversationId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: child,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let src_id = DocumentId(s.mint_id().unwrap());
        let src_scope = DocumentScope::Conversation {
            conversation_id: ROOT_CONVERSATION_ID,
        };
        let dst_scope = DocumentScope::Conversation { conversation_id: child };
        let seq1 = s
            .commit(vec![StorageWrite::DocumentCreate {
                record: doc_create(
                    src_id,
                    "doc.copyable",
                    src_scope,
                    None,
                    Some(DocumentHistory::Rewindable),
                    Some(DocumentFork::AsOf),
                ),
                content: base_content(1, json!({ "count": 1 })),
            }])
            .unwrap();
        s.commit(vec![StorageWrite::DocumentChange {
            id: src_id,
            content: delta_content(1, json!([["s", ["count"], 2]])),
        }])
        .unwrap();

        let copy_id = DocumentId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::DocumentCopy {
            record: doc_create(
                copy_id,
                "doc.copyable",
                dst_scope,
                None,
                Some(DocumentHistory::Rewindable),
                Some(DocumentFork::AsOf),
            ),
            source: DocumentCopySource {
                id: src_id,
                at: DocumentPoint::At(seq1),
            },
        }])
        .unwrap();
        assert_eq!(
            s.document(copy_id, DocumentPoint::Current).unwrap().unwrap().value,
            json_obj(json!({ "count": 1 }))
        );

        let bad_copy_id = DocumentId(s.mint_id().unwrap());
        let err = s
            .commit(vec![StorageWrite::DocumentCopy {
                record: doc_create(
                    bad_copy_id,
                    "doc.different",
                    dst_scope,
                    None,
                    Some(DocumentHistory::Rewindable),
                    Some(DocumentFork::AsOf),
                ),
                source: DocumentCopySource {
                    id: src_id,
                    at: DocumentPoint::Current,
                },
            }])
            .unwrap_err();
        assert!(err.message().contains("was rejected"));
        assert!(s.document(bad_copy_id, DocumentPoint::Current).unwrap().is_none());
    });
}

pub fn case_22_version_transitions_and_current_only_historical_rejection() {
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
        let seq1 = s
            .commit(vec![StorageWrite::DocumentCreate {
                record: doc_create(
                    doc_id,
                    "doc.latest",
                    DocumentScope::Conversation {
                        conversation_id: ROOT_CONVERSATION_ID,
                    },
                    None,
                    Some(DocumentHistory::Latest),
                    Some(DocumentFork::Initial),
                ),
                content: base_content(1, json!({ "v": 1 })),
            }])
            .unwrap();
        let hist_err = s.document(doc_id, DocumentPoint::At(seq1)).unwrap_err();
        assert_eq!(hist_err.name(), "StorageRequestError");
        assert!(hist_err.message().contains("does not retain historical content"));

        let delta_err = s
            .commit(vec![StorageWrite::DocumentChange {
                id: doc_id,
                content: delta_content(2, json!([["s", ["v"], 2]])),
            }])
            .unwrap_err();
        assert!(delta_err.message().contains("version transition requires a base"));

        s.commit(vec![StorageWrite::DocumentChange {
            id: doc_id,
            content: base_content(2, json!({ "v": 2 })),
        }])
        .unwrap();
        let cur = s.document(doc_id, DocumentPoint::Current).unwrap().unwrap();
        assert_eq!(cur.version, 2);
        assert_eq!(cur.value, json_obj(json!({ "v": 2 })));
        assert_eq!(cur.deltas_since_base, 0);
    });
}

pub fn case_23_logical_addresses_and_exact_scope_scans() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let t_id = TaskId(s.mint_id().unwrap());
        let d_sess = DocumentId(s.mint_id().unwrap());
        let d_conv = DocumentId(s.mint_id().unwrap());
        let d_task = DocumentId(s.mint_id().unwrap());
        let d_keyed = DocumentId(s.mint_id().unwrap());

        s.commit(vec![
            StorageWrite::DocumentCreate {
                record: doc_create(d_sess, "shared.kind", DocumentScope::Session, None, None, None),
                content: base_content(1, json!({ "scope": "session" })),
            },
            StorageWrite::DocumentCreate {
                record: doc_create(
                    d_conv,
                    "shared.kind",
                    DocumentScope::Conversation {
                        conversation_id: ROOT_CONVERSATION_ID,
                    },
                    None,
                    Some(DocumentHistory::Latest),
                    Some(DocumentFork::Initial),
                ),
                content: base_content(1, json!({ "scope": "conversation" })),
            },
            StorageWrite::DocumentCreate {
                record: doc_create(
                    d_task,
                    "shared.kind",
                    DocumentScope::Task { task_id: t_id },
                    None,
                    None,
                    None,
                ),
                content: base_content(1, json!({ "scope": "task" })),
            },
            StorageWrite::DocumentCreate {
                record: doc_create(d_keyed, "shared.kind", DocumentScope::Session, Some(""), None, None),
                content: base_content(1, json!({ "scope": "session-empty-key" })),
            },
        ])
        .unwrap();

        let unkeyed = s
            .find_document(
                &DocumentAddress {
                    kind: "shared.kind".to_owned(),
                    scope: DocumentScope::Session,
                    key: None,
                },
                DocumentPoint::Current,
            )
            .unwrap()
            .unwrap();
        assert_eq!(unkeyed.identity.id, d_sess);

        let empty_key = s
            .find_document(
                &DocumentAddress {
                    kind: "shared.kind".to_owned(),
                    scope: DocumentScope::Session,
                    key: Some(String::new()),
                },
                DocumentPoint::Current,
            )
            .unwrap()
            .unwrap();
        assert_eq!(empty_key.identity.id, d_keyed);

        let session_docs = s
            .scan_documents(
                &DocumentQuery {
                    scope: DocumentScope::Session,
                    kind: Some("shared.kind".to_owned()),
                    at: DocumentPoint::Current,
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(
            session_docs.items.iter().map(|d| d.identity.id).collect::<Vec<_>>(),
            vec![d_sess, d_keyed]
        );

        let task_docs = s
            .scan_documents(
                &DocumentQuery {
                    scope: DocumentScope::Task { task_id: t_id },
                    kind: None,
                    at: DocumentPoint::Current,
                },
                10,
                None,
            )
            .unwrap();
        assert_eq!(
            task_docs.items.iter().map(|d| d.identity.id).collect::<Vec<_>>(),
            vec![d_task]
        );
    });
}

pub fn case_24_document_lifecycle_atomicity_and_empty_lifetime() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let d1 = DocumentId(s.mint_id().unwrap());
        let scope = DocumentScope::Conversation {
            conversation_id: ROOT_CONVERSATION_ID,
        };
        let seq = s
            .commit(vec![
                StorageWrite::DocumentCreate {
                    record: doc_create(
                        d1,
                        "doc.ephemeral",
                        scope,
                        None,
                        Some(DocumentHistory::Rewindable),
                        Some(DocumentFork::AsOf),
                    ),
                    content: base_content(1, json!({ "gone": true })),
                },
                StorageWrite::DocumentRetire { id: d1 },
            ])
            .unwrap();
        assert!(s.document(d1, DocumentPoint::Current).unwrap().is_none());
        assert!(s.document(d1, DocumentPoint::At(seq)).unwrap().is_none());

        let d2 = DocumentId(s.mint_id().unwrap());
        s.commit(vec![StorageWrite::DocumentCreate {
            record: doc_create(
                d2,
                "doc.ephemeral",
                scope,
                None,
                Some(DocumentHistory::Rewindable),
                Some(DocumentFork::AsOf),
            ),
            content: base_content(1, json!({ "alive": true })),
        }])
        .unwrap();
        let d3 = DocumentId(s.mint_id().unwrap());
        let dup_err = s
            .commit(vec![StorageWrite::DocumentCreate {
                record: doc_create(
                    d3,
                    "doc.ephemeral",
                    scope,
                    None,
                    Some(DocumentHistory::Rewindable),
                    Some(DocumentFork::AsOf),
                ),
                content: base_content(1, json!({ "dup": true })),
            }])
            .unwrap_err();
        assert!(dup_err.message().contains("already has a current incarnation"));
    });
}

pub fn case_25_refuses_create_and_change_same_doc_either_order() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        for order in ["create first", "change first"] {
            let id = DocumentId(s.mint_id().unwrap());
            let create = StorageWrite::DocumentCreate {
                record: doc_create(id, "twice", DocumentScope::Session, Some(order), None, None),
                content: base_content(1, json!({ "x": 1 })),
            };
            let change = StorageWrite::DocumentChange {
                id,
                content: delta_content(1, json!([["s", ["x"], 2]])),
            };
            let writes = if order == "create first" {
                vec![create, change]
            } else {
                vec![change, create]
            };
            let err = s.commit(writes).unwrap_err();
            assert!(
                err.message().contains("more than one content command"),
                "{order}: unexpected error: {}",
                err.message()
            );
            assert!(s.document(id, DocumentPoint::Current).unwrap().is_none());
        }
    });
}

pub fn case_26_rolls_back_records_and_indexes_on_document_failure() {
    run_on_both(|s| {
        s.commit(vec![StorageWrite::Conversation {
            value: ConversationRecord {
                id: ROOT_CONVERSATION_ID,
                parent: None,
                owner: None,
            },
        }])
        .unwrap();
        let e_id = EntryId(s.mint_id().unwrap());
        let t_id = TaskId(s.mint_id().unwrap());
        let missing_doc = DocumentId(s.mint_id().unwrap());
        let err = s
            .commit(vec![
                StorageWrite::Entry {
                    value: make_entry(e_id, ROOT_CONVERSATION_ID),
                },
                StorageWrite::Task {
                    value: make_pending_task(t_id, ROOT_CONVERSATION_ID, "rolled"),
                },
                StorageWrite::DocumentChange {
                    id: missing_doc,
                    content: base_content(1, json!({ "bad": true })),
                },
            ])
            .unwrap_err();
        assert!(err.message().contains("Unknown document"));
        assert!(s.entry(e_id).unwrap().is_none());
        assert!(s.task(t_id).unwrap().is_none());
    });
}
