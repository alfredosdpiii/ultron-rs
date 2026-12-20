//! Port of upstream `test/session-checkpoints-migrations.test.ts`, run against every backend.
//! Not ported: strict-JSON checks of migration results (an `ultron_json::Value` is always strict JSON).

#![allow(clippy::type_complexity, reason = "test helper callback signatures")]

use crate::session_support;

use chord_delta::{Op, path};
use durable::{
    DocDefinition, DocSemantics, Owner, SessionError, Storage, TaskDefinition, TaskId, TaskOptions,
    TaskOutcome, TaskState, Tx,
};
use session_support::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use ultron_json::{JsonMap, JsonValue as Value, json_object};

fn session_doc(kind: &str, version: u64, initial: Value) -> DocDefinition {
    DocDefinition::new(kind, version, DocSemantics::Session, move |_| {
        initial.clone()
    })
}

fn counter() -> Arc<AtomicUsize> {
    Arc::new(AtomicUsize::new(0))
}

fn touch(t: &TestSession, doc: &durable::Doc) {
    t.session
        .commit(|tx| tx.doc(doc, Owner::Session).map(drop))
        .unwrap();
}

fn bump(t: &TestSession, doc: &durable::Doc, field: &str) {
    t.session
        .commit(|tx| {
            let draft = tx.doc(doc, Owner::Session)?;
            let count = draft.get(&path![field])?.unwrap().as_i64().unwrap();
            Ok(draft.set(&path![field], Value::from(count + 1))?)
        })
        .unwrap();
}

fn set(t: &TestSession, doc: &durable::Doc, field: &str, value: Value) {
    t.session
        .commit(|tx| Ok(tx.doc(doc, Owner::Session)?.set(&path![field], value)?))
        .unwrap();
}

fn task_doc(kind: &str, version: u64, initial: Value) -> DocDefinition {
    DocDefinition::new(kind, version, DocSemantics::Task, move |_| initial.clone())
}

fn create_task(t: &TestSession) -> TaskId {
    let conversation_id = t.create_conversation();
    let work = TaskDefinition::new("checkpoint.work", 1, |_| json_object!());
    t.session
        .commit(|tx| {
            let options = TaskOptions {
                conversation_id: Some(conversation_id),
                ..TaskOptions::default()
            };
            tx.create_task(&work, Value::Null, options)
        })
        .unwrap()
}

/// Run `change`, then settle the task as completed in the same commit, which retires its documents.
fn settle_task(
    t: &TestSession,
    task_id: TaskId,
    change: impl FnOnce(&mut Tx<'_>) -> Result<(), SessionError>,
) {
    t.session
        .commit(|tx| {
            let mut task = tx.task(task_id)?.unwrap();
            change(tx)?;
            task.state = TaskState::Terminal {
                outcome: TaskOutcome::Completed {
                    result: Value::Null,
                },
            };
            tx.set_task(task)
        })
        .unwrap();
}

fn read(t: &TestSession, doc: &durable::Doc) -> Option<Arc<Value>> {
    t.session.snapshot(doc, Owner::Session).unwrap()
}

/// `(type, content.kind)` of every document write of one commit.
fn document_writes(writes: &[durable::StorageWrite]) -> Vec<Value> {
    writes
        .iter()
        .map(json)
        .filter(|w| {
            matches!(
                field(w, "type").as_str(),
                Some("document.create" | "document.change" | "document.retire")
            )
        })
        .collect()
}

fn change_kinds(t: &TestSession) -> Vec<String> {
    t.storage
        .commits()
        .iter()
        .flatten()
        .map(json)
        .filter(|w| field(w, "type").as_str() == Some("document.change"))
        .map(|w| {
            field(field(&w, "content"), "kind")
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn predicate_called_with_its_definition() {
    each_backend(|backend| {
        let doc = session_doc("checkpoint.receiver", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(|definition, value, _, _| {
                let initial = (definition.initial)(&Value::Null);
                Ok(field(value, "count").as_i64().unwrap()
                    == field(&initial, "count").as_i64().unwrap() + 2)
            })
            .define()
            .unwrap();
        let t = TestSession::open(backend);
        for count in 0..=2 {
            set(&t, &doc, "count", Value::from(count));
        }
        assert_eq!(change_kinds(&t), ["delta", "base"]);
    });
}

#[test]
fn select_bases_for_nonempty_batches() {
    each_backend(|backend| {
        let calls: Arc<Mutex<Vec<(Value, Vec<Value>)>>> = Arc::default();
        let false_calls: Arc<Mutex<Vec<(Value, Vec<Value>)>>> = Arc::default();
        let (sink, false_sink) = (calls.clone(), false_calls.clone());
        let ops_json = |ops: &[Op]| ops.iter().map(Op::to_json).collect::<Vec<_>>();
        let base_doc = session_doc("checkpoint.base", 1, jv(r#"{"items":[]}"#))
            .checkpoint_when(move |_, value, ops, _| {
                sink.lock().unwrap().push((value.clone(), ops_json(ops)));
                Ok(true)
            })
            .define()
            .unwrap();
        let delta_doc = session_doc("checkpoint.delta", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(move |_, value, ops, _| {
                false_sink
                    .lock()
                    .unwrap()
                    .push((value.clone(), ops_json(ops)));
                Ok(false)
            })
            .define()
            .unwrap();
        let default_doc = session_doc("checkpoint.default", 1, jv(r#"{"count":0}"#))
            .define()
            .unwrap();
        let t = TestSession::open(backend);
        t.session
            .commit(|tx| {
                for doc in [&base_doc, &delta_doc, &default_doc] {
                    tx.doc(doc, Owner::Session)?;
                }
                Ok(())
            })
            .unwrap();
        assert!(calls.lock().unwrap().is_empty() && false_calls.lock().unwrap().is_empty());
        assert!(document_writes(&t.storage.last_commit()).iter().all(|w| {
            field(w, "type").as_str() == Some("document.create")
                && field(field(w, "content"), "kind").as_str() == Some("base")
        }));

        t.session
            .commit(|tx| {
                tx.doc(&base_doc, Owner::Session)?
                    .push(&path!["items"], vec![Value::from("x")])?;
                tx.doc(&delta_doc, Owner::Session)?
                    .set(&path!["count"], Value::from(1))?;
                tx.doc(&default_doc, Owner::Session)?
                    .set(&path!["count"], Value::from(1))?;
                Ok(())
            })
            .unwrap();
        let writes: Vec<Value> = document_writes(&t.storage.last_commit());
        assert_eq!(
            writes
                .iter()
                .map(|w| field(field(w, "content"), "kind").clone())
                .collect::<Vec<_>>(),
            [
                Value::from("base"),
                Value::from("delta"),
                Value::from("delta")
            ]
        );
        let (calls, false_calls) = (calls.lock().unwrap(), false_calls.lock().unwrap());
        assert_eq!(calls.len(), 1);
        assert_eq!(false_calls.len(), 1);
        let snapshot = read(&t, &base_doc).unwrap();
        let delta_snapshot = read(&t, &delta_doc).unwrap();
        let published = document_changes(&t.last_publication());
        assert_eq!(calls[0].0, *snapshot);
        assert_eq!(calls[0].1, published[0].ops);
        assert_eq!(calls[0].1, [jv(r#"["p",["items"],0,0,["x"]]"#)]);
        assert_eq!(false_calls[0].0, *delta_snapshot);
        assert_eq!(false_calls[0].1, published[1].ops);
        assert_eq!(
            Value::Array(false_calls[0].1.clone()),
            *field(field(&writes[1], "content"), "ops")
        );
        assert_eq!(*field(field(&writes[0], "content"), "value"), *snapshot);
    });
}

#[test]
fn pass_delta_count_since_newest_base() {
    each_backend(|backend| {
        let seen: Arc<Mutex<Vec<usize>>> = Arc::default();
        let (v1_seen, v2_seen) = (seen.clone(), seen.clone());
        let v1 = session_doc("checkpoint.deltas-since-base", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(move |_, _, _, info| {
                v1_seen.lock().unwrap().push(info.deltas_since_base);
                Ok(info.deltas_since_base >= 2)
            })
            .define()
            .unwrap();
        let v2 = session_doc("checkpoint.deltas-since-base", 2, jv(r#"{"count":0}"#))
            .migrate(|value, _| {
                Ok(json_object!("count" => value.get("count").cloned().unwrap_or(Value::Null)))
            })
            .checkpoint_when(move |_, _, _, info| {
                v2_seen.lock().unwrap().push(info.deltas_since_base);
                Ok(false)
            })
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &v1);

        bump(&t, &v1, "count");
        bump(&t, &v1, "count");
        bump(&t, &v1, "count");
        t.reopen();
        bump(&t, &v1, "count");
        assert_eq!(*seen.lock().unwrap(), [0, 1, 2, 0]);
        let commits = t.storage.commits();
        let kinds: Vec<Value> = commits[commits.len() - 4..]
            .iter()
            .map(|writes| field(field(&json(&writes[0]), "content"), "kind").clone())
            .collect();
        assert_eq!(
            kinds,
            [
                Value::from("delta"),
                Value::from("delta"),
                Value::from("base"),
                Value::from("delta"),
            ]
        );
        // A required version base resets the count without calling the predicate.
        bump(&t, &v2, "count");
        bump(&t, &v2, "count");
        assert_eq!(*seen.lock().unwrap(), [0, 1, 2, 0, 0]);
        let commits = t.storage.commits();
        assert_matches(
            &json(&commits[commits.len() - 2][0]),
            json_object!("content" => json_object!("kind" => "base", "version" => 2u64)),
        );
    });
}

#[test]
fn call_predicate_for_structural_no_ops() {
    each_backend(|backend| {
        let calls = counter();
        let counted = calls.clone();
        let doc = session_doc("checkpoint.no-op", 1, jv(r#"{"items":["a","b"]}"#))
            .checkpoint_when(move |_, _, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(false)
            })
            .define()
            .unwrap();
        let t = TestSession::open(backend);
        touch(&t, &doc);
        let commits = t.storage.commit_count();
        t.session
            .commit(|tx| {
                let value = tx.doc(&doc, Owner::Session)?;
                value.push(&path!["items"], vec![Value::from("x")])?;
                value.pop(&path!["items"])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(t.storage.commit_count(), commits);
        t.session
            .commit(|tx| {
                let value = tx.doc(&doc, Owner::Session)?;
                let first = value.shift(&path!["items"])?.unwrap();
                value.unshift(&path!["items"], vec![first])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_matches(
            &json(&t.storage.last_commit()[0]),
            json_object!("type" => "document.change", "content" => json_object!("kind" => "delta")),
        );
    });
}

#[test]
fn rollback_every_prepared_document() {
    each_backend(|backend| {
        let throw = Arc::new(AtomicBool::new(true));
        let first_calls = counter();
        let counted = first_calls.clone();
        let first = session_doc("checkpoint.rollback.first", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(move |_, _, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(false)
            })
            .define()
            .unwrap();
        let throwing = throw.clone();
        let second = session_doc("checkpoint.rollback.second", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(move |_, _, _, _| {
                if throwing.load(Ordering::SeqCst) {
                    Err("checkpoint failed".into())
                } else {
                    Ok(false)
                }
            })
            .define()
            .unwrap();
        let t = TestSession::open(backend);
        t.session
            .commit(|tx| {
                tx.doc(&first, Owner::Session)?;
                tx.doc(&second, Owner::Session)?;
                Ok(())
            })
            .unwrap();
        let (first_value, second_value) = (read(&t, &first).unwrap(), read(&t, &second).unwrap());
        let (commits, published) = (t.storage.commit_count(), t.publication_count());
        let error = t
            .session
            .commit(|tx| {
                tx.doc(&first, Owner::Session)?
                    .set(&path!["count"], Value::from(1))?;
                tx.doc(&second, Owner::Session)?
                    .set(&path!["count"], Value::from(2))?;
                Ok(())
            })
            .unwrap_err();
        assert_eq!(error, SessionError::Error("checkpoint failed".into()));
        assert_eq!(first_calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(t.publication_count(), published);
        assert!(Arc::ptr_eq(&read(&t, &first).unwrap(), &first_value));
        assert!(Arc::ptr_eq(&read(&t, &second).unwrap(), &second_value));
        throw.store(false, Ordering::SeqCst);
        t.session
            .commit(|tx| {
                tx.doc(&first, Owner::Session)?
                    .set(&path!["count"], Value::from(3))?;
                tx.doc(&second, Owner::Session)?
                    .set(&path!["count"], Value::from(4))?;
                Ok(())
            })
            .unwrap();
        assert_eq!(*read(&t, &first).unwrap(), jv(r#"{"count":3}"#));
        assert_eq!(*read(&t, &second).unwrap(), jv(r#"{"count":4}"#));
    });
}

#[test]
fn replay_deltas_after_false_decisions() {
    each_backend(|backend| {
        let calls = counter();
        let counted = calls.clone();
        let doc = session_doc("checkpoint.tail", 1, jv(r#"{"values":[]}"#))
            .checkpoint_when(move |_, _, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(false)
            })
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &doc);
        for value in 1..=8 {
            t.session
                .commit(|tx| {
                    Ok(tx
                        .doc(&doc, Owner::Session)?
                        .push(&path!["values"], vec![Value::from(value)])?)
                })
                .unwrap();
        }
        assert_eq!(change_kinds(&t), vec!["delta"; 8]);
        assert_eq!(calls.load(Ordering::SeqCst), 8);
        t.reopen();
        assert_eq!(
            *read(&t, &doc).unwrap(),
            jv(r#"{"values":[1,2,3,4,5,6,7,8]}"#)
        );
    });
}

#[test]
fn keep_root_replacement_as_delta() {
    each_backend(|backend| {
        let mut initial = JsonMap::with_capacity(4_100);
        for index in 0..4_100 {
            initial.insert(format!("field{index}"), Value::from(0));
        }
        let doc = session_doc("checkpoint.root-replacement", 1, Value::Object(initial))
            .checkpoint_when(|_, _, _, _| Ok(false))
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &doc);
        t.session
            .commit(|tx| {
                let value = tx.doc(&doc, Owner::Session)?;
                for index in 0..4_100 {
                    value.set(&path![format!("field{index}")], Value::from(1))?;
                }
                Ok(())
            })
            .unwrap();
        let write = json(&t.storage.last_commit()[0]);
        assert_eq!(field(&write, "type"), &Value::from("document.change"));
        assert_eq!(
            field(field(&write, "content"), "kind"),
            &Value::from("delta")
        );
        let ops = field(field(&write, "content"), "ops").as_array().unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].as_array().unwrap()[0].as_str(), Some("r"));
        t.reopen();
        let value = read(&t, &doc).unwrap();
        assert_eq!(field(&value, "field4099"), &Value::from(1));
    });
}

#[test]
fn ordinary_selection_before_retirement() {
    each_backend(|backend| {
        let calls = counter();
        let counted = calls.clone();
        let doc = task_doc("checkpoint.retire", 1, jv(r#"{"count":0}"#))
            .checkpoint_when(move |_, _, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(true)
            })
            .define()
            .unwrap();
        let t = TestSession::open(backend);
        let task_id = create_task(&t);
        let owner = Owner::Task(task_id);
        t.session
            .commit(|tx| tx.doc(&doc, owner).map(drop))
            .unwrap();
        settle_task(&t, task_id, |tx| {
            Ok(tx.doc(&doc, owner)?.set(&path!["count"], Value::from(1))?)
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let writes = document_writes(&t.storage.last_commit());
        assert_eq!(writes.len(), 2);
        assert_matches(
            &writes[0],
            json_object!("type" => "document.change", "content" => json_object!("kind" => "base")),
        );
        assert_matches(&writes[1], json_object!("type" => "document.retire"));
    });
}

#[test]
fn migrate_read_only_once_per_cold_load() {
    each_backend(|backend| {
        let old = session_doc("migration.read-only", 1, jv(r#"{"count":2}"#))
            .define()
            .unwrap();
        let calls = counter();
        let counted = calls.clone();
        let current = session_doc("migration.read-only", 3, jv(r#"{"count":0,"labels":[]}"#))
            .migrate(move |value, from| {
                assert_eq!(from, 1);
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(json_object!(
                    "count" => value.get("count").cloned().unwrap_or(Value::Null),
                    "labels" => vec![Value::from("migrated")],
                ))
            })
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &old);
        t.reopen();

        let commits = t.storage.commit_count();
        let first = read(&t, &current).unwrap();

        assert!(Arc::ptr_eq(&read(&t, &current).unwrap(), &first));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(*first, jv(r#"{"count":2,"labels":["migrated"]}"#));
        t.reopen();

        let second = read(&t, &current).unwrap();
        assert!(!Arc::ptr_eq(&second, &first));
        assert_eq!(second, first);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(t.storage.commit_count(), commits);
    });
}

#[test]
fn write_required_base_then_deltas() {
    each_backend(|backend| {
        let old = session_doc("migration.transition", 1, jv(r#"{"count":4}"#))
            .define()
            .unwrap();
        let checkpoints = counter();
        let counted = checkpoints.clone();
        let current = session_doc("migration.transition", 3, jv(r#"{"count":0}"#))
            .migrate(|value, from| {
                Ok(json_object!(
                    "count" => value.get("count").and_then(Value::as_u64).unwrap() + from - 1
                ))
            })
            .checkpoint_when(move |_, _, _, _| {
                counted.fetch_add(1, Ordering::SeqCst);
                Ok(false)
            })
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &old);
        t.reopen();
        assert_eq!(*read(&t, &current).unwrap(), jv(r#"{"count":4}"#));
        let snapshot = read(&t, &current).unwrap();
        touch(&t, &current);
        assert_matches(
            &json(&t.storage.last_commit()[0]),
            json_object!(
                "type" => "document.change",
                "content" => json_object!(
                    "kind" => "base",
                    "version" => 3u64,
                    "value" => jv(r#"{"count":4}"#),
                ),
            ),
        );
        assert_eq!(checkpoints.load(Ordering::SeqCst), 0);
        let published = document_changes(&t.last_publication());
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].version, Some(3));
        assert_eq!(**published[0].value.as_ref().unwrap(), jv(r#"{"count":4}"#));
        assert!(published[0].ops.is_empty());
        assert!(Arc::ptr_eq(&read(&t, &current).unwrap(), &snapshot));

        set(&t, &current, "count", Value::from(7));
        assert_matches(
            &json(&t.storage.last_commit()[0]),
            json_object!(
                "type" => "document.change",
                "content" => json_object!("kind" => "delta", "version" => 3u64),
            ),
        );
        assert_eq!(checkpoints.load(Ordering::SeqCst), 1);
        t.reopen();
        assert_eq!(*read(&t, &current).unwrap(), jv(r#"{"count":7}"#));
    });
}

#[test]
fn coalesce_later_edits_into_one_base() {
    each_backend(|backend| {
        let old = session_doc("migration.rollback", 1, jv(r#"{"count":1}"#))
            .define()
            .unwrap();
        let migrations = counter();
        let counted = migrations.clone();
        let current = session_doc(
            "migration.rollback",
            2,
            jv(r#"{"count":0,"migrated":false}"#),
        )
        .migrate(move |value, _| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(json_object!(
                "count" => value.get("count").cloned().unwrap_or(Value::Null),
                "migrated" => true,
            ))
        })
        .define()
        .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &old);
        t.reopen();
        let commits = t.storage.commit_count();
        let error = t
            .session
            .commit(|tx| {
                tx.doc(&current, Owner::Session)?
                    .set(&path!["count"], Value::from(8))?;
                Err::<(), _>(SessionError::Error("rollback".into()))
            })
            .unwrap_err();
        assert_eq!(error.to_string(), "rollback");
        assert_eq!(t.storage.commit_count(), commits);
        assert_eq!(
            *read(&t, &current).unwrap(),
            jv(r#"{"count":1,"migrated":true}"#)
        );
        assert_eq!(migrations.load(Ordering::SeqCst), 1);
        t.session
            .commit(|tx| {
                let value = tx.doc(&current, Owner::Session)?;
                value.set(&path!["count"], Value::from(9))?;
                value.set(&path!["migrated"], Value::Bool(false))?;
                Ok(())
            })
            .unwrap();
        let committed = t.storage.last_commit();
        let writes = document_writes(&committed);
        let id = field(&json(&committed[0]), "id").clone();
        assert_eq!(
            writes,
            vec![json_object!(
                "type" => "document.change",
                "id" => id,
                "content" => json_object!(
                    "kind" => "base",
                    "version" => 2u64,
                    "value" => jv(r#"{"count":9,"migrated":false}"#),
                ),
            )]
        );
        let published = document_changes(&t.last_publication()).remove(0);
        assert!(Arc::ptr_eq(
            published.value.as_ref().unwrap(),
            &read(&t, &current).unwrap()
        ));
        assert_eq!(
            published.ops,
            [
                jv(r#"["s",["count"],9]"#),
                jv(r#"["s",["migrated"],false]"#)
            ]
        );
        assert_eq!(migrations.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn reject_incompatible_stored_versions() {
    each_backend(|backend| {
        let v2 = session_doc("migration.compatibility", 2, jv(r#"{"count":2}"#))
            .define()
            .unwrap();
        let v1 = session_doc("migration.compatibility", 1, jv(r#"{"count":1}"#))
            .define()
            .unwrap();
        let v3 = session_doc("migration.compatibility", 3, jv(r#"{"count":3}"#))
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        touch(&t, &v2);
        t.reopen();
        let commits = t.storage.commit_count();
        let id = field(field(&json(&t.storage.last_commit()[0]), "record"), "id").clone();
        let newer = format!("Document {id} (migration.compatibility) has newer version 2 than 1");
        assert_eq!(
            t.session
                .snapshot(&v1, Owner::Session)
                .unwrap_err()
                .to_string(),
            newer
        );
        assert_eq!(
            t.session
                .commit(|tx| tx.doc(&v1, Owner::Session).map(drop))
                .unwrap_err()
                .to_string(),
            newer
        );
        let missing =
            format!("Document {id} (migration.compatibility) requires migration from version 2");
        assert_eq!(
            t.session
                .snapshot(&v3, Owner::Session)
                .unwrap_err()
                .to_string(),
            missing
        );
        assert_eq!(
            t.session
                .commit(|tx| tx.doc(&v3, Owner::Session).map(drop))
                .unwrap_err()
                .to_string(),
            missing
        );
        assert_eq!(t.storage.commit_count(), commits);
    });
}

#[test]
fn required_base_before_retirement() {
    each_backend(|backend| {
        let old = task_doc("migration.retire", 1, jv(r#"{"count":1}"#))
            .define()
            .unwrap();
        let current = task_doc("migration.retire", 2, jv(r#"{"count":0}"#))
            .migrate(|value, _| {
                Ok(json_object!("count" => value.get("count").cloned().unwrap_or(Value::Null)))
            })
            .checkpoint_when(|_, _, _, _| Err("must not run".into()))
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        let task_id = create_task(&t);
        let owner = Owner::Task(task_id);
        t.session
            .commit(|tx| tx.doc(&old, owner).map(drop))
            .unwrap();
        t.reopen();
        settle_task(&t, task_id, |tx| tx.doc(&current, owner).map(drop));
        let writes = document_writes(&t.storage.last_commit());
        assert_eq!(writes.len(), 2);
        assert_matches(
            &writes[0],
            json_object!(
                "type" => "document.change",
                "content" => json_object!(
                    "kind" => "base",
                    "version" => 2u64,
                    "value" => jv(r#"{"count":1}"#),
                ),
            ),
        );
        assert_matches(&writes[1], json_object!("type" => "document.retire"));
    });
}

#[test]
fn leave_unaccessed_documents_untouched() {
    each_backend(|backend| {
        let first_v1 = session_doc("migration.lazy.first", 1, jv(r#"{"count":1}"#))
            .define()
            .unwrap();
        let second_v1 = session_doc("migration.lazy.second", 1, jv(r#"{"count":2}"#))
            .define()
            .unwrap();
        let first_v2 = session_doc("migration.lazy.first", 2, jv(r#"{"count":0}"#))
            .migrate(|value, _| {
                Ok(json_object!("count" => value.get("count").cloned().unwrap_or(Value::Null)))
            })
            .define()
            .unwrap();
        let mut t = TestSession::open(backend);
        t.session
            .commit(|tx| {
                tx.doc(&first_v1, Owner::Session)?;
                tx.doc(&second_v1, Owner::Session)?;
                Ok(())
            })
            .unwrap();
        t.reopen();
        let commits = t.storage.commit_count();
        assert_eq!(*read(&t, &first_v2).unwrap(), jv(r#"{"count":1}"#));
        assert_eq!(t.storage.commit_count(), commits);
        let address = durable::DocumentAddress {
            kind: "migration.lazy.second".into(),
            scope: durable::DocumentScope::Session,
            key: None,
        };
        let record = t
            .storage
            .find_document(&address, durable::DocumentPoint::Current)
            .unwrap()
            .unwrap();
        let stored = t
            .storage
            .document(record.identity.id, durable::DocumentPoint::Current)
            .unwrap()
            .unwrap();
        assert_eq!(stored.version, 1);
    });
}

fn v1_doc() -> durable::Doc {
    session_doc("cache.versioned", 1, jv(r#"{"name":"first"}"#))
        .define()
        .unwrap()
}

fn v2_doc() -> durable::Doc {
    session_doc("cache.versioned", 2, jv(r#"{"names":[]}"#))
        .migrate(|value, _| {
            Ok(json_object!("names" => vec![value.get("name").cloned().unwrap_or(Value::Null)]))
        })
        .define()
        .unwrap()
}

#[test]
fn cache_migrates_without_unloading() {
    each_backend(|backend| {
        let t = TestSession::open(backend);
        touch(&t, &v1_doc());
        assert_eq!(*read(&t, &v1_doc()).unwrap(), jv(r#"{"name":"first"}"#));
        // Reloaded extension code accesses the still-cached document with a newer definition.
        assert_eq!(*read(&t, &v2_doc()).unwrap(), jv(r#"{"names":["first"]}"#));
        t.session
            .commit(|tx| {
                Ok(tx
                    .doc(&v2_doc(), Owner::Session)?
                    .push(&path!["names"], vec![Value::from("second")])
                    .map(drop)?)
            })
            .unwrap();
        assert_matches(
            &document_writes(&t.storage.last_commit())[0],
            json_object!(
                "type" => "document.change",
                "content" => json_object!(
                    "version" => 2u64,
                    "kind" => "base",
                    "value" => jv(r#"{"names":["first","second"]}"#),
                ),
            ),
        );
        let error = t.session.snapshot(&v1_doc(), Owner::Session).unwrap_err();
        assert!(error.to_string().contains("newer version 2"), "{error}");
    });
}

#[test]
fn serve_older_definition_from_storage() {
    each_backend(|backend| {
        let mut t = TestSession::open(backend);
        touch(&t, &v1_doc());
        t.reopen();
        assert_eq!(*read(&t, &v2_doc()).unwrap(), jv(r#"{"names":["first"]}"#));
        assert_eq!(*read(&t, &v1_doc()).unwrap(), jv(r#"{"name":"first"}"#));
        set(&t, &v1_doc(), "name", Value::from("renamed"));
        assert_eq!(
            *read(&t, &v2_doc()).unwrap(),
            jv(r#"{"names":["renamed"]}"#)
        );
    });
}
