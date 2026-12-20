//! Port of upstream `test/session-documents.test.ts` ("Session document transactions"), run against every backend.

use crate::session_support;

use chord_delta::path;
use durable::{
    DocDefinition, DocSemantics, DocumentFork, DocumentHistory, Owner, SessionError, StorageError,
    TaskId, TaskRecord, TaskState,
};
use session_support::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use ultron_json::{JsonValue as Value, json_object};

fn conversation(history: DocumentHistory, fork: DocumentFork) -> DocSemantics {
    DocSemantics::Conversation { history, fork }
}

fn live_value() -> Value {
    jv(r#"{"items":[],"nested":{"count":0},"other":{"label":"x"}}"#)
}

fn live_doc() -> durable::Doc {
    DocDefinition::new(
        "test.live",
        1,
        conversation(DocumentHistory::Latest, DocumentFork::Initial),
        |_| live_value(),
    )
    .define()
    .unwrap()
}

fn counter_doc() -> durable::Doc {
    DocDefinition::new("test.counter", 1, DocSemantics::Session, |_| {
        jv(r#"{"count":0}"#)
    })
    .define()
    .unwrap()
}

fn setup_live(backend: Backend) -> (TestSession, durable::ConversationId) {
    let t = TestSession::open(backend);
    let c = t.create_conversation();
    t.session
        .commit(|tx| {
            let live = tx.doc(&live_doc(), Owner::Conversation(c))?;
            live.push(&path!["items"], vec![Value::from("a"), Value::from("b")])?;
            Ok(())
        })
        .unwrap();
    (t, c)
}

fn snapshot(t: &TestSession, doc: &durable::Doc, owner: Owner) -> Option<Arc<Value>> {
    t.session.snapshot(doc, owner).unwrap()
}

#[test]
fn create_initial_base_on_first_access() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        let c = t.create_conversation();
        t.session
            .commit(|tx| {
                tx.doc(&live_doc(), Owner::Conversation(c))?
                    .set(&path!["message"], Value::from("hello"))?;
                Ok(())
            })
            .unwrap();
        let writes = t.storage.last_commit();
        assert_eq!(writes.len(), 1);
        assert_matches(
            &json(&writes[0]),
            json_object!(
                "type" => "document.create",
                "record" => json_object!(
                    "kind" => "test.live",
                    "scope" => json_object!("kind" => "conversation", "conversationId" => c.0),
                    "history" => "latest",
                    "fork" => "initial",
                ),
                "content" => jv(concat!(
                    r#"{"kind":"base","version":1,"value":{"message":"hello","#,
                    r#""items":[],"nested":{"count":0},"other":{"label":"x"}}}"#,
                )),
            ),
        );
        let value = snapshot(&t, &live_doc(), Owner::Conversation(c)).unwrap();
        assert_eq!(
            *value,
            jv(r#"{"message":"hello","items":[],"nested":{"count":0},"other":{"label":"x"}}"#)
        );
        let publication = t.last_publication();
        let published = &document_changes(&publication)[0];
        assert_eq!(published.record.created_at, publication.seq);
        assert!(Arc::ptr_eq(published.value.as_ref().unwrap(), &value));
        assert_eq!(published.conversation_id, Some(c));
    });
}

#[test]
fn never_create_on_snapshot() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        let c = t.create_conversation();
        let before = t.storage.commit_count();
        assert_eq!(snapshot(&t, &live_doc(), Owner::Conversation(c)), None);
        assert_eq!(snapshot(&t, &counter_doc(), Owner::Session), None);
        assert_eq!(t.storage.commit_count(), before);
        assert_eq!(t.storage.mint_count(), 1);
    });
}

#[test]
fn shared_snapshots_keep_prior_revisions() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let first = snapshot(&t, &live_doc(), owner).unwrap();
        assert!(Arc::ptr_eq(
            &snapshot(&t, &live_doc(), owner).unwrap(),
            &first
        ));
        t.session
            .commit(|tx| {
                Ok(tx
                    .doc(&live_doc(), owner)?
                    .set(&path!["nested", "count"], Value::from(1))?)
            })
            .unwrap();
        let second = snapshot(&t, &live_doc(), owner).unwrap();
        assert!(!Arc::ptr_eq(&second, &first));
        assert_eq!(field(field(&first, "nested"), "count"), &Value::from(0));
        assert_eq!(field(field(&second, "nested"), "count"), &Value::from(1));
    });
}

#[test]
fn publish_adopted_revision_and_ops() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        t.session
            .commit(|tx| {
                let live = tx.doc(&live_doc(), owner)?;
                live.set(&path!["other"], jv(r#"{"label":"y"}"#))?;
                live.push(&path!["items"], vec![Value::from("c")])?;
                Ok(())
            })
            .unwrap();
        let value = snapshot(&t, &live_doc(), owner).unwrap();
        let published = document_changes(&t.last_publication()).remove(0);
        assert!(Arc::ptr_eq(published.value.as_ref().unwrap(), &value));
        let admitted = json(&t.storage.last_commit()[0]);
        assert_eq!(field(&admitted, "type"), &Value::from("document.change"));
        let content = field(&admitted, "content");
        assert_eq!(field(content, "kind"), &Value::from("delta"));
        assert_eq!(&Value::Array(published.ops.clone()), field(content, "ops"));
        assert_eq!(
            published.ops,
            vec![
                jv(r#"["s",["other"],{"label":"y"}]"#),
                jv(r#"["p",["items"],2,0,["c"]]"#)
            ]
        );
    });
}

#[test]
fn suppress_writes_for_empty_batches() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let (commits, published) = (t.storage.commit_count(), t.publication_count());
        t.session
            .commit(|tx| {
                let live = tx.doc(&live_doc(), Owner::Conversation(c))?;
                live.set(&path!["nested", "count"], Value::from(0))?;
                live.push(&path!["items"], vec![Value::from("z")])?;
                live.pop(&path!["items"])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(t.publication_count(), published);
    });
}

#[test]
fn replayable_nonempty_structural_no_ops() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let before = snapshot(&t, &live_doc(), owner).unwrap();
        t.session
            .commit(|tx| {
                let live = tx.doc(&live_doc(), owner)?;
                let first = live.shift(&path!["items"])?.unwrap();
                live.unshift(&path!["items"], vec![first])?;
                Ok(())
            })
            .unwrap();
        assert_matches(
            &json(&t.storage.last_commit()[0]),
            jv(r#"{"type":"document.change","content":{"kind":"delta"}}"#),
        );
        let after = snapshot(&t, &live_doc(), owner).unwrap();
        assert_eq!(after, before);
        assert!(!Arc::ptr_eq(&after, &before));
        assert_eq!(
            document_changes(&t.last_publication())[0].ops,
            vec![
                jv(r#"["p",["items"],0,1,[]]"#),
                jv(r#"["p",["items"],0,0,["a"]]"#)
            ]
        );
    });
}

#[test]
fn revoke_escaped_drafts_on_settle() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let escaped = t
            .session
            .commit(|tx| {
                let live = tx.doc(&live_doc(), owner)?;
                live.set(&path!["message"], Value::from("inside"))?;
                Ok(live)
            })
            .unwrap();
        assert_eq!(
            escaped.get(&path!["message"]).unwrap_err().to_string(),
            "Cannot use a settled overlay"
        );
        assert!(
            escaped
                .set(&path!["message"], Value::from("outside"))
                .is_err()
        );
        assert!(escaped.get(&path!["items"]).is_err());
        assert!(
            escaped
                .push(&path!["items"], vec![Value::from("outside")])
                .is_err()
        );
        assert_eq!(
            field(&snapshot(&t, &live_doc(), owner).unwrap(), "message"),
            &Value::from("inside")
        );
        let returned = t.session.commit(|tx| tx.doc(&live_doc(), owner)).unwrap();
        assert!(returned.get(&path!["message"]).is_err());
    });
}

#[test]
fn abort_every_change_on_callback_fail() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let before = snapshot(&t, &live_doc(), owner).unwrap();
        let commits = t.storage.commit_count();
        let error = t
            .session
            .commit(|tx| {
                tx.doc(&live_doc(), owner)?
                    .set(&path!["message"], Value::from("lost"))?;
                tx.doc(&counter_doc(), Owner::Session)?
                    .set(&path!["count"], Value::from(5))?;
                Err::<(), _>(SessionError::Error("callback failed".into()))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "callback failed");
        assert_eq!(t.storage.commit_count(), commits);
        assert!(Arc::ptr_eq(
            &snapshot(&t, &live_doc(), owner).unwrap(),
            &before
        ));
        assert_eq!(snapshot(&t, &counter_doc(), Owner::Session), None);
        t.session
            .commit(|tx| {
                Ok(tx
                    .doc(&live_doc(), owner)?
                    .set(&path!["message"], Value::from("kept"))?)
            })
            .unwrap();
        assert_eq!(
            field(&snapshot(&t, &live_doc(), owner).unwrap(), "message"),
            &Value::from("kept")
        );
    });
}

#[test]
fn memoize_duplicate_acquisition_once() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        let c = t.create_conversation();
        let inits = Arc::new(AtomicUsize::new(0));
        let counted = inits.clone();
        let doc = DocDefinition::new(
            "test.live",
            1,
            conversation(DocumentHistory::Latest, DocumentFork::Initial),
            move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                live_value()
            },
        )
        .define()
        .unwrap();
        let mints = t.storage.mint_count();
        t.session
            .commit(|tx| {
                let first = tx.doc(&doc, Owner::Conversation(c))?;
                let second = tx.doc(&doc, Owner::Conversation(c))?;
                assert!(first.ptr_eq(&second));
                assert!(tx.doc(&doc, Owner::Conversation(c))?.ptr_eq(&first));
                first.set(&path!["message"], Value::from("once"))?;
                Ok(())
            })
            .unwrap();
        assert_eq!(inits.load(Ordering::SeqCst), 1);
        assert_eq!(t.storage.mint_count(), mints + 1);
        assert_eq!(types(&t.storage.last_commit()), ["document.create"]);
    });
}

#[test]
fn reject_semantics_or_version_mismatch() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let rewindable = DocDefinition::new(
            "test.live",
            1,
            conversation(DocumentHistory::Rewindable, DocumentFork::AsOf),
            |_| live_value(),
        )
        .define()
        .unwrap();
        let v2 = DocDefinition::new(
            "test.live",
            2,
            conversation(DocumentHistory::Latest, DocumentFork::Initial),
            |_| live_value(),
        )
        .define()
        .unwrap();
        let semantics = t.session.snapshot(&rewindable, owner).unwrap_err();
        assert!(
            semantics
                .to_string()
                .contains("does not match the supplied definition semantics")
        );
        assert_eq!(semantics.name(), "TypeError");
        let error = t
            .session
            .commit(|tx| tx.doc(&rewindable, owner).map(drop))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("does not match the supplied definition semantics")
        );
        let error = t
            .session
            .commit(|tx| tx.doc(&v2, owner).map(drop))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires migration from version 1"),
            "{error}"
        );
    });
}

#[test]
fn rollback_on_batch_assembly_failure() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        t.session
            .commit(|tx| {
                Ok(tx
                    .doc(&counter_doc(), Owner::Session)?
                    .set(&path!["count"], Value::from(1))?)
            })
            .unwrap();
        let live = snapshot(&t, &live_doc(), owner).unwrap();
        let counter = snapshot(&t, &counter_doc(), Owner::Session).unwrap();
        let commits = t.storage.commit_count();
        let missing = TaskRecord {
            id: TaskId(999),
            conversation_id: c,
            kind: "missing".into(),
            version: 1,
            input: Value::Null,
            owner: None,

            background: false,
            abort_requested: false,
            abort_reason: None,
            abandon_on_restart: false,

            started_at: None,
            ended_at: None,

            state: TaskState::Pending {
                checkpoint: jv(r#"{"phase":"start"}"#),
            },

            memos: None,
        };
        let error = t
            .session
            .commit(|tx| {
                tx.doc(&live_doc(), owner)?
                    .set(&path!["message"], Value::from("lost"))?;
                tx.doc(&counter_doc(), Owner::Session)?
                    .set(&path!["count"], Value::from(2))?;
                tx.set_task(missing)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "Task 999 does not exist");
        assert_eq!(t.storage.commit_count(), commits);
        assert!(Arc::ptr_eq(
            &snapshot(&t, &live_doc(), owner).unwrap(),
            &live
        ));
        assert!(Arc::ptr_eq(
            &snapshot(&t, &counter_doc(), Owner::Session).unwrap(),
            &counter
        ));
        t.session
            .commit(|tx| {
                tx.doc(&live_doc(), owner)?
                    .set(&path!["message"], Value::from("next"))?;
                tx.doc(&counter_doc(), Owner::Session)?
                    .set(&path!["count"], Value::from(3))?;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            field(
                &snapshot(&t, &counter_doc(), Owner::Session).unwrap(),
                "count"
            ),
            &Value::from(3)
        );
    });
}

#[test]
fn fail_session_on_storage_error() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let before = snapshot(&t, &live_doc(), owner).unwrap();
        let published = t.publication_count();
        t.storage
            .fail_next_commit(StorageError::Failed("disk vanished".into()));
        let error = t
            .session
            .commit(|tx| {
                Ok(tx
                    .doc(&live_doc(), owner)?
                    .set(&path!["message"], Value::from("uncertain"))?)
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "disk vanished");
        assert_eq!(t.publication_count(), published);
        assert_eq!(before.get("message"), None);
        assert_eq!(
            t.session.snapshot(&live_doc(), owner).unwrap_err().name(),
            "SessionFailed"
        );
        let failed = t.session.commit(|_| Ok(())).unwrap_err();
        assert_eq!(failed.name(), "SessionFailed");
        assert_eq!(
            failed.to_string(),
            "Session failed after a storage error; close and reopen it"
        );
        assert_eq!(
            failed,
            SessionError::Failed(Box::new(SessionError::Storage(StorageError::Failed(
                "disk vanished".into()
            ))))
        );
        t.session.close().unwrap();
    });
}

#[test]
fn keep_prior_revision_during_settle() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let before = snapshot(&t, &live_doc(), owner).unwrap();
        let copy = (*before).clone();
        let gate = t.storage.hold_commits();
        let session = t.session.clone();
        let commit = std::thread::spawn(move || {
            session.commit(|tx| {
                let live = tx.doc(&live_doc(), owner)?;

                live.push(&path!["items"], vec![Value::from("c")])?;
                live.set(&path!["nested", "count"], Value::from(9))?;
                Ok(())
            })
        });
        gate.wait_entered();
        assert!(Arc::ptr_eq(
            &snapshot(&t, &live_doc(), owner).unwrap(),
            &before
        ));
        assert_eq!(*before, copy);
        gate.release();
        commit.join().unwrap().unwrap();
        assert_eq!(
            field(&snapshot(&t, &live_doc(), owner).unwrap(), "items"),
            &jv(r#"["a","b","c"]"#)
        );
        assert_eq!(*before, copy);
    });
}

#[test]
fn complete_publications_after_adoption() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let published = t.publication_count();
        let result = t
            .session
            .commit(|tx| {
                tx.doc(&live_doc(), Owner::Conversation(c))?
                    .set(&path!["message"], Value::from("m"))?;
                Ok("done")
            })
            .unwrap();
        assert_eq!(result, "done");
        assert_eq!(t.publication_count(), published + 1);
    });
}

#[test]
fn sync_close_and_unsubscription() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let active = calls.clone();
        t.session
            .subscribe_close(move || active.lock().unwrap().push("active"))
            .unwrap();
        let removed = calls.clone();
        let subscription = t
            .session
            .subscribe_close(move || removed.lock().unwrap().push("removed"))
            .unwrap();
        subscription.unsubscribe();
        t.session.close().unwrap();
        assert_eq!(*calls.lock().unwrap(), ["active"]);
    });
}

#[test]
fn close_settles_admits_rejects_later() {
    each_backend(|backend| {
        let (t, c) = setup_live(backend);
        let owner = Owner::Conversation(c);
        let gate = t.storage.hold_commits();
        let admitted = {
            let session = t.session.clone();
            std::thread::spawn(move || {
                session.commit(|tx| {
                    Ok(tx
                        .doc(&live_doc(), owner)?
                        .set(&path!["message"], Value::from("admitted"))?)
                })
            })
        };
        gate.wait_entered();
        let queued = {
            let session = t.session.clone();
            std::thread::spawn(move || {
                session.commit(|tx| {
                    Ok(tx
                        .doc(&live_doc(), owner)?
                        .set(&path!["message"], Value::from("queued"))?)
                })
            })
        };
        let admitted_snapshot = {
            let session = t.session.clone();
            std::thread::spawn(move || session.snapshot(&counter_doc(), Owner::Session))
        };
        eventually(|| t.session.line_len() >= 3);
        let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let began = closing.clone();
        t.session
            .subscribe_close(move || began.store(true, Ordering::SeqCst))
            .unwrap();
        let closed = {
            let session = t.session.clone();
            std::thread::spawn(move || session.close())
        };
        eventually(|| closing.load(Ordering::SeqCst));
        assert_eq!(
            t.session.commit(|_| Ok(())).unwrap_err(),
            SessionError::Closed
        );
        assert_eq!(
            t.session
                .snapshot(&live_doc(), owner)
                .unwrap_err()
                .to_string(),
            "Session is closed"
        );
        gate.release();
        admitted.join().unwrap().unwrap();
        queued.join().unwrap().unwrap();
        assert_eq!(admitted_snapshot.join().unwrap().unwrap(), None);
        closed.join().unwrap().unwrap();
        let address = durable::DocumentAddress {
            kind: "test.live".into(),
            scope: durable::DocumentScope::Conversation { conversation_id: c },
            key: None,
        };
        let stored =
            durable::Storage::find_document(&t.storage, &address, durable::DocumentPoint::Current);
        assert!(stored.is_err());
        let messages: Vec<Value> = t
            .storage
            .commits()
            .iter()
            .rev()
            .take(2)
            .map(|writes| field(field(&json(&writes[0]), "content"), "ops").clone())
            .collect();
        assert_eq!(
            messages,
            [
                jv(r#"[["s",["message"],"queued"]]"#),
                jv(r#"[["s",["message"],"admitted"]]"#)
            ]
        );
    });
}
