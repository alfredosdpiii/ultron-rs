//! Port of upstream `test/session-forks.test.ts` ("Session conversation document forks"), run against every backend.

#![allow(clippy::type_complexity, reason = "test helper callback signatures")]

use crate::session_support;

use chord_delta::path;
use durable::{
    ConversationOwnership, DocDefinition, DocSemantics, DocumentAddress, DocumentFork,
    DocumentHistory, DocumentPoint, DocumentScope, EntryDraft, EntryQuery, Owner, SessionEnd,
    SessionError, Storage, StorageError, TaskDefinition, TaskOptions,
};
use session_support::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use ultron_json::{JsonValue as Value, json_object};

fn semantics(history: DocumentHistory, fork: DocumentFork) -> DocSemantics {
    DocSemantics::Conversation { history, fork }
}

const AS_OF: DocSemantics = DocSemantics::Conversation {
    history: DocumentHistory::Rewindable,
    fork: DocumentFork::AsOf,
};
const CURRENT: DocSemantics = DocSemantics::Conversation {
    history: DocumentHistory::Latest,
    fork: DocumentFork::Current,
};

fn value_doc(kind: &str, semantics: DocSemantics, initial: &'static str) -> durable::Doc {
    DocDefinition::new(
        kind,
        1,
        semantics,
        move |_| json_object!("value" => initial),
    )
    .define()
    .unwrap()
}

fn set_value(draft: chord_delta::Draft, value: Value) -> Result<(), SessionError> {
    Ok(draft.set(&path!["value"], value)?)
}

fn fork(
    t: &TestSession,
    parent: durable::ConversationId,
    at: durable::EntryId,
) -> durable::ConversationRecord {
    t.session
        .commit(|tx| tx.fork_conversation(parent, at, ConversationOwnership::Ownerless))
        .unwrap()
}

fn point(
    tx: &mut durable::Tx<'_>,
    conversation: durable::ConversationId,
    kind: &str,
) -> durable::EntryId {
    tx.append_entry(conversation, EntryDraft::new(kind))
        .unwrap()
        .id
}

fn read(
    t: &TestSession,
    doc: &durable::Doc,
    conversation: durable::ConversationId,
) -> Option<Value> {
    t.session
        .snapshot(doc, Owner::Conversation(conversation))
        .unwrap()
        .map(|v| (*v).clone())
}

fn address(kind: &str, conversation_id: durable::ConversationId) -> DocumentAddress {
    DocumentAddress {
        kind: kind.into(),
        scope: DocumentScope::Conversation { conversation_id },
        key: None,
    }
}

#[test]
fn copy_bases_leave_initial_docs_absent() {
    each_backend(|backend| {
        let as_of = value_doc("fork.policies.as-of", AS_OF, "as-initial");
        let current = value_doc("fork.policies.current", CURRENT, "current-initial");
        let initial = value_doc(
            "fork.policies.initial",
            semantics(DocumentHistory::Latest, DocumentFork::Initial),
            "fresh",
        );
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let p = Owner::Conversation(parent);
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "fork-point");
                set_value(tx.doc(&as_of, p)?, Value::from("as-at-fork"))?;
                set_value(tx.doc(&current, p)?, Value::from("current-at-fork"))?;
                set_value(tx.doc(&initial, p)?, Value::from("parent-only"))?;
                Ok(at)
            })
            .unwrap();
        t.session
            .commit(|tx| {
                set_value(tx.doc(&as_of, p)?, Value::from("as-after-fork"))?;
                set_value(tx.doc(&current, p)?, Value::from("current-when-copied"))
            })
            .unwrap();
        let reads = t.storage.document_reads();
        let child = fork(&t, parent, fork_at);
        assert_eq!(t.storage.document_reads(), reads);

        assert_eq!(
            read(&t, &as_of, child.id),
            Some(jv(r#"{"value":"as-at-fork"}"#))
        );
        assert_eq!(
            read(&t, &current, child.id),
            Some(jv(r#"{"value":"current-when-copied"}"#))
        );
        assert_eq!(read(&t, &initial, child.id), None);

        let admitted: Vec<Value> = t.storage.last_commit().iter().map(json).collect();
        let copies: Vec<&Value> = admitted
            .iter()
            .filter(|w| field(w, "type").as_str() == Some("document.copy"))
            .collect();
        assert_eq!(copies.len(), 2);
        assert!(copies.iter().all(|w| field(field(w, "record"), "scope")
            == &json_object!("kind" => "conversation", "conversationId" => child.id.0)));
        let publication = t.last_publication();
        let copied = document_copy_changes(&publication);
        assert_eq!(copied.len(), 2);

        for (record, conversation_id, source) in &copied {
            assert_eq!(record.created_at, publication.seq);
            assert_eq!(*conversation_id, child.id);
            let write = copies
                .iter()
                .find(|w| field(field(w, "record"), "id") == &Value::from(record.identity.id.0))
                .unwrap();
            assert_eq!(source, field(write, "source"));
        }

        let parent_record = t.storage.find_document(
            &address("fork.policies.as-of", parent),
            DocumentPoint::Current,
        );
        let child_record = t.storage.find_document(
            &address("fork.policies.as-of", child.id),
            DocumentPoint::Current,
        );
        assert_ne!(
            parent_record.unwrap().unwrap().identity.id,
            child_record.unwrap().unwrap().identity.id
        );

        t.session
            .commit(|tx| {
                set_value(
                    tx.doc(&as_of, Owner::Conversation(child.id))?,
                    Value::from("child-independent"),
                )
            })
            .unwrap();
        assert_eq!(
            read(&t, &as_of, parent),
            Some(jv(r#"{"value":"as-after-fork"}"#))
        );
        assert_eq!(
            read(&t, &as_of, child.id),
            Some(jv(r#"{"value":"child-independent"}"#))
        );
        t.session
            .commit(|tx| {
                set_value(
                    tx.doc(&initial, Owner::Conversation(child.id))?,
                    Value::from("child-created"),
                )
            })
            .unwrap();
        assert_eq!(
            read(&t, &initial, child.id),
            Some(jv(r#"{"value":"child-created"}"#))
        );
    });
}

#[test]
fn use_final_commit_state_exclude_later() {
    each_backend(|backend| {
        let doc = value_doc("fork.same-commit", AS_OF, "initial");
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let (fork_at, excluded) = t
            .session
            .commit(|tx| {
                let fork_at = point(tx, parent, "included");
                set_value(
                    tx.doc(&doc, Owner::Conversation(parent))?,
                    Value::from("final-state-of-commit"),
                )?;
                Ok((fork_at, point(tx, parent, "excluded")))
            })
            .unwrap();
        let child = fork(&t, parent, fork_at);
        assert_eq!(
            read(&t, &doc, child.id),
            Some(jv(r#"{"value":"final-state-of-commit"}"#))
        );
        let query = EntryQuery {
            conversation_id: child.id,
            min_entry_id: None,
            max_entry_id: None,
            order: None,
        };
        let visible = t
            .session
            .commit(|tx| tx.scan_entries(&query, 10, None))
            .unwrap();
        let ids: Vec<_> = visible.items.iter().map(|entry| entry.id).collect();
        assert!(ids.contains(&fork_at));
        assert!(!ids.contains(&excluded));
    });
}

#[test]
fn select_owning_ancestor_and_parent() {
    each_backend(|backend| {
        let as_of = value_doc("fork.ancestry.as-of", AS_OF, "initial");
        let current = value_doc("fork.ancestry.current", CURRENT, "initial");
        let t = TestSession::open(backend);
        let root = t.create_conversation();
        let inherited = t
            .session
            .commit(|tx| {
                let at = point(tx, root, "root");

                set_value(tx.doc(&as_of, Owner::Conversation(root))?, Value::from("root-at-entry"))?;
                set_value(
                    tx.doc(&current, Owner::Conversation(root))?,
                    Value::from("root-current"),
                )?;
                Ok(at)
            })
            .unwrap();
        let parent = fork(&t, root, inherited);
        let parent_entry = t
            .session
            .commit(|tx| {
                let at = point(tx, parent.id, "parent");
                set_value(
                    tx.doc(&as_of, Owner::Conversation(parent.id))?,
                    Value::from("parent-at-own-entry"),
                )?;
                set_value(
                    tx.doc(&current, Owner::Conversation(parent.id))?,
                    Value::from("parent-current"),
                )?;
                Ok(at)
            })
            .unwrap();
        let inherited_fork = fork(&t, parent.id, inherited);
        assert_eq!(
            read(&t, &as_of, inherited_fork.id),
            Some(jv(r#"{"value":"root-at-entry"}"#))
        );
        assert_eq!(
            read(&t, &current, inherited_fork.id),
            Some(jv(r#"{"value":"parent-current"}"#))
        );
        let own_fork = fork(&t, parent.id, parent_entry);
        assert_eq!(
            read(&t, &as_of, own_fork.id),
            Some(jv(r#"{"value":"parent-at-own-entry"}"#))
        );
        assert_eq!(
            read(&t, &current, own_fork.id),
            Some(jv(r#"{"value":"parent-current"}"#))
        );
    });
}

#[test]
fn copy_stored_value_and_version() {
    each_backend(|backend| {
        let v1 = DocDefinition::new("fork.stored-version", 1, AS_OF, |_| jv(r#"{"count":1}"#))
            .define()
            .unwrap();
        let migrations = Arc::new(AtomicUsize::new(0));
        let counted = migrations.clone();
        let v3 = DocDefinition::new("fork.stored-version", 3, AS_OF, |_| {
            jv(r#"{"count":0,"migrated":false}"#)
        })
        .migrate(move |value, from| {
            assert_eq!(from, 1);
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(json_object!(
                "count" => value.get("count").cloned().unwrap_or(Value::Null),
                "migrated" => true,
            ))
        })
        .define()
        .unwrap();
        let mut t = TestSession::open(backend);
        let parent = t.create_conversation();
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");
                tx.doc(&v1, Owner::Conversation(parent))?;
                Ok(at)
            })
            .unwrap();
        t.reopen();
        assert_eq!(
            read(&t, &v3, parent),
            Some(jv(r#"{"count":1,"migrated":true}"#))
        );
        assert_eq!(migrations.load(Ordering::SeqCst), 1);
        let child = fork(&t, parent, fork_at);
        assert_eq!(migrations.load(Ordering::SeqCst), 1);
        let record = t
            .storage
            .find_document(
                &address("fork.stored-version", child.id),
                DocumentPoint::Current,
            )
            .unwrap()
            .unwrap();
        let stored = t
            .storage
            .document(record.identity.id, DocumentPoint::Current)
            .unwrap()
            .unwrap();
        assert_eq!(
            (stored.version, Value::Object(stored.value)),
            (1, jv(r#"{"count":1}"#))
        );
        assert_eq!(
            read(&t, &v3, child.id),
            Some(jv(r#"{"count":1,"migrated":true}"#))
        );
        assert_eq!(migrations.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn coalesce_migration_and_override() {
    each_backend(|backend| {
        let v1 = DocDefinition::new("fork.override", 1, AS_OF, |_| jv(r#"{"count":2}"#))
            .define()
            .unwrap();
        let checkpoints = Arc::new(AtomicUsize::new(0));
        let counted = checkpoints.clone();
        let v2 = DocDefinition::new("fork.override", 2, AS_OF, |_| {
            jv(r#"{"count":0,"migrated":false}"#)
        })
        .migrate(|value, _| {
            Ok(json_object!(
                "count" => value.get("count").cloned().unwrap_or(Value::Null),
                "migrated" => true,
            ))
        })
        .checkpoint_when(move |_, _, _, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(false)
        })
        .define()
        .unwrap();
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");
                tx.doc(&v1, Owner::Conversation(parent))?;
                Ok(at)
            })
            .unwrap();
        let reads = t.storage.document_reads();
        let child = t
            .session
            .commit(|tx| {
                let created =
                    tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)?;
                tx.doc(&v2, Owner::Conversation(created.id))?
                    .set(&path!["count"], Value::from(9))?;
                Ok(created)
            })
            .unwrap();
        assert_eq!(t.storage.document_reads(), reads + 1);
        let creates: Vec<Value> = t
            .storage
            .last_commit()
            .iter()
            .map(json)
            .filter(|w| field(w, "type").as_str() == Some("document.create"))
            .collect();
        assert_eq!(creates.len(), 1);
        assert_eq!(
            field(&creates[0], "content"),
            &jv(r#"{"kind":"base","version":2,"value":{"count":9,"migrated":true}}"#)
        );
        assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
        let documents = document_changes(&t.last_publication());
        assert_eq!(
            documents.iter().map(|d| d.version).collect::<Vec<_>>(),
            [Some(2)]
        );
        assert_eq!(
            read(&t, &v2, child.id),
            Some(jv(r#"{"count":9,"migrated":true}"#))
        );
        let parent_record = t
            .storage
            .find_document(&address("fork.override", parent), DocumentPoint::Current)
            .unwrap()
            .unwrap();
        let parent_stored = t
            .storage
            .document(parent_record.identity.id, DocumentPoint::Current)
            .unwrap();
        assert_eq!(parent_stored.unwrap().version, 1);
    });
}

#[test]
fn reject_invisible_fork_points() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        let root = t.create_conversation();
        let (visible, hidden) = t
            .session
            .commit(|tx| Ok((point(tx, root, "visible"), point(tx, root, "hidden"))))
            .unwrap();
        let parent = fork(&t, root, visible);
        let (commits, published) = (t.storage.commit_count(), t.publication_count());
        let error = t
            .session
            .commit(|tx| tx.fork_conversation(parent.id, hidden, ConversationOwnership::Ownerless))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "Entry {} is not visible from conversation {}",
                hidden.0, parent.id.0
            )
        );
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(t.publication_count(), published);
        let independent = t
            .session
            .commit(|tx| tx.create_conversation(ConversationOwnership::Ownerless))
            .unwrap();
        assert_eq!(
            t.storage.conversation(independent.id).unwrap(),
            Some(independent)
        );
    });
}

#[test]
fn reject_source_writes_in_fork_tx() {
    each_backend(|backend| {
        let current = value_doc("fork.same-transaction-current", CURRENT, "committed");
        let as_of = value_doc("fork.same-transaction-as-of", AS_OF, "committed");
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let p = Owner::Conversation(parent);
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");
                tx.doc(&current, p)?;
                tx.doc(&as_of, p)?;
                Ok(at)
            })
            .unwrap();
        let commits = t.storage.commit_count();
        let attempts: [&dyn Fn(&mut durable::Tx<'_>) -> Result<(), SessionError>; 3] = [
            &|tx| {
                set_value(tx.doc(&current, p)?, Value::from("before-fork"))?;
                tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)
                    .map(drop)
            },
            &|tx| {
                tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)?;
                set_value(tx.doc(&current, p)?, Value::from("after-fork"))
            },
            &|tx| {
                set_value(tx.doc(&as_of, p)?, Value::from("as-of-write"))?;
                tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)
                    .map(drop)
            },
        ];
        for attempt in attempts {
            let error = t.session.commit(attempt).unwrap_err();
            assert!(
                error
                    .to_string()
                    .starts_with("Cannot change fork source document"),
                "{error}"
            );
        }
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(
            read(&t, &current, parent),
            Some(jv(r#"{"value":"committed"}"#))
        );
        let child = fork(&t, parent, fork_at);
        assert_eq!(
            read(&t, &current, child.id),
            Some(jv(r#"{"value":"committed"}"#))
        );
    });
}

#[test]
fn roll_back_copied_bases_on_failure() {
    each_backend(|backend| {
        let copied = value_doc("fork.rollback.copied", AS_OF, "copied");
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failing = fail.clone();
        let failure = DocDefinition::new("fork.rollback.failure", 1, DocSemantics::Session, |_| {
            jv(r#"{"count":0}"#)
        })
        .checkpoint_when(move |_, _, _, _| {
            if failing.load(Ordering::SeqCst) {
                Err("checkpoint failed".into())
            } else {
                Ok(false)
            }
        })
        .define()
        .unwrap();
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");
                tx.doc(&copied, Owner::Conversation(parent))?;
                tx.doc(&failure, Owner::Session)?;
                Ok(at)
            })
            .unwrap();
        let (commits, published) = (t.storage.commit_count(), t.publication_count());
        let mut child = None;
        let error = t
            .session
            .commit(|tx| {
                child = Some(
                    tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)?
                        .id,
                );
                Ok(tx
                    .doc(&failure, Owner::Session)?
                    .set(&path!["count"], Value::from(1))?)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "checkpoint failed");
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(t.publication_count(), published);
        assert_eq!(t.storage.conversation(child.unwrap()).unwrap(), None);
        fail.store(false, Ordering::SeqCst);
        t.session
            .commit(|tx| {
                Ok(tx
                    .doc(&failure, Owner::Session)?
                    .set(&path!["count"], Value::from(2))?)
            })
            .unwrap();
        assert_eq!(
            *t.session
                .snapshot(&failure, Owner::Session)
                .unwrap()
                .unwrap(),
            jv(r#"{"count":2}"#)
        );
        assert_eq!(read(&t, &copied, parent), Some(jv(r#"{"value":"copied"}"#)));
    });
}

#[test]
fn fail_session_on_rejected_fork_commit() {
    each_backend(|backend| {
        let doc = value_doc("fork.storage-rejected", AS_OF, "source");
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let fork_at = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");
                tx.doc(&doc, Owner::Conversation(parent))?;
                Ok(at)
            })
            .unwrap();
        let rejection = StorageError::Failed("copy rejected".into());
        t.storage.fail_next_commit(rejection.clone());
        let mut rejected_child = None;
        let error = t
            .session
            .commit(|tx| {
                rejected_child = Some(
                    tx.fork_conversation(parent, fork_at, ConversationOwnership::Ownerless)?
                        .id,
                );
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error, SessionError::Storage(rejection.clone()));
        let failed = t
            .session
            .commit(|tx| tx.create_conversation(ConversationOwnership::Ownerless))
            .unwrap_err();
        assert_eq!(failed.name(), "SessionFailed");
        assert_eq!(
            failed,
            SessionError::Failed(Box::new(SessionError::Storage(rejection.clone())))
        );
        // The failed Session closed its Storage; reopened, it holds nothing of the batch.
        assert_eq!(
            t.session.wait_closed(),
            SessionEnd::Failed(SessionError::Storage(rejection))
        );
        t.storage.reopen();
        assert_eq!(
            t.storage.conversation(rejected_child.unwrap()).unwrap(),
            None
        );
    });
}

#[test]
fn copy_only_conversation_documents() {
    each_backend(|backend| {
        let copied = value_doc("fork.scope.conversation", CURRENT, "conversation");
        let session_only = value_doc("fork.scope.session", DocSemantics::Session, "session");
        let task_only = value_doc("fork.scope.task", DocSemantics::Task, "task");
        let work = TaskDefinition::new("fork.scope.work", 1, |_| json_object!());
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let (fork_at, task_id) = t
            .session
            .commit(|tx| {
                let at = point(tx, parent, "point");

                let options = TaskOptions {
                    conversation_id: Some(parent),
                    ..TaskOptions::default()
                };

                let task_id = tx.create_task(&work, Value::Null, options)?;
                tx.doc(&copied, Owner::Conversation(parent))?;
                tx.doc(&session_only, Owner::Session)?;
                tx.doc(&task_only, Owner::Task(task_id))?;
                Ok((at, task_id))
            })
            .unwrap();
        let child = fork(&t, parent, fork_at);
        let copies: Vec<Value> = t
            .storage
            .last_commit()
            .iter()
            .map(json)
            .filter(|w| field(w, "type").as_str() == Some("document.copy"))
            .map(|w| field(field(&w, "record"), "kind").clone())
            .collect();
        assert_eq!(copies, [Value::from("fork.scope.conversation")]);
        let published: Vec<String> = document_copy_changes(&t.last_publication())
            .into_iter()
            .map(|(record, ..)| record.identity.kind)
            .collect();
        assert_eq!(published, ["fork.scope.conversation"]);
        assert_eq!(
            read(&t, &copied, child.id),
            Some(jv(r#"{"value":"conversation"}"#))
        );
        assert_eq!(
            t.session
                .snapshot(&session_only, Owner::Session)
                .unwrap()
                .map(|v| (*v).clone()),
            Some(jv(r#"{"value":"session"}"#))
        );
        assert_eq!(
            t.session
                .snapshot(&task_only, Owner::Task(task_id))
                .unwrap()
                .map(|v| (*v).clone()),
            Some(jv(r#"{"value":"task"}"#))
        );
    });
}

#[test]
fn copy_documents_across_scan_pages() {
    each_backend(|backend| {
        let docs: Vec<durable::Doc> = (0..260)
            .map(|index| {
                DocDefinition::new(
                    &format!("fork.pagination.{index}"),
                    1,
                    CURRENT,
                    move |_| json_object!("value" => index),
                )
                .define()
                .unwrap()
            })
            .collect();
        let t = TestSession::open(backend);
        let parent = t.create_conversation();
        let fork_at = t
            .session
            .commit(|tx| Ok(point(tx, parent, "point")))
            .unwrap();
        t.session
            .commit(|tx| {
                for doc in &docs {
                    tx.doc(doc, Owner::Conversation(parent))?;
                }
                Ok(())
            })
            .unwrap();
        let child = fork(&t, parent, fork_at);
        assert_eq!(
            types(&t.storage.last_commit())
                .iter()
                .filter(|k| *k == "document.copy")
                .count(),
            260
        );
        assert_eq!(
            read(&t, &docs[0], child.id),
            Some(json_object!("value" => 0))
        );
        assert_eq!(
            read(&t, &docs[259], child.id),
            Some(json_object!("value" => 259))
        );
    });
}
