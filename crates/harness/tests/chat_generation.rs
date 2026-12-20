//! Port of upstream Pi Durable `test/harness-generation.test.ts` and `test/harness-generation-recovery.test.ts`
//! (spec §8.3): answers, partials, `no_model`, durable retry backoff, deferred polling, aborts, pinned request options
//! and provider session IDs, settings read at each decision, faults and orphans, and recovery after reopen (rerun
//! preparation, resend the pinned request, convert a committed partial, resume a backoff or a poll).
//!
//! RLM-first divergence: the model's tool list is exactly the REPL tool, so every first preparation appends a
//! `ultron.system` entry declaring it; upstream's tool-less setups expect none. Expected entry kinds include it.
//! Not ported: registry and section-wrapper cases (no extension registry for sections) and "rejects a registry
//! without the built-in tasks" (the ChatHarness installs them).

use crate::chat_support;
use crate::support;
use crate::support::JsonAt;

use std::sync::{Arc, Mutex};

use ai_types::OrderedMap as IndexMap;
use ai_types::{
    AssistantMessage, AssistantMessageEvent, DeferredHandle, Message, Model, StopReason,
    TranscriptContext,
};
use chat_support::*;
use durable::{
    CommitChange, ConversationOwnership, DocumentContent, EntryDraft, Owner, StorageWrite,
    SubmissionCreate, SubmissionStatus, SubmissionType, TaskDefinition, TaskId, TaskOptions,
    TaskQuery,
};
use harness::chat::docs::{AGENT, INBOX, LIVE, PROVIDER, USAGE};
use harness::chat::faux::{
    Faux, FauxOptions, FauxStep, error_message, message, text_message, unanswered,
};
use harness::chat::{
    AgentChange, ChatHarness, Conversation, ModelRef, Models, Settings, StreamRequest,
    SubmissionDraft,
};
use harness::scheduler::{AbortResult, Cancel, HarnessError, Result};
use support::*;
use ultron_json::JsonValue as Value;

fn kinds(conversation: &Conversation) -> Vec<String> {
    conversation
        .entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.kind)
        .collect()
}

fn run_task(chat: &ChatHarness, conversation: &Conversation) -> TaskId {
    let mut id = None;
    eventually(|| {
        id = live(chat, conversation.id).at("run").at("taskId").as_u64();
        id.is_some()
    });
    TaskId(id.unwrap())
}

fn checkpoint(chat: &ChatHarness, id: TaskId) -> Value {
    js(&chat.get_task(id).unwrap().unwrap().state)
        .at("checkpoint")
        .clone()
}

fn collect_live_values(publication: &durable::CommitPublication, sink: &Mutex<Vec<Value>>) {
    for change in &publication.changes {
        let CommitChange::Document { record, value, .. } = change else {
            continue;
        };
        if record.identity.kind != "ultron.live" {
            continue;
        }
        if let Some(map) = value.as_ref().and_then(|v| v.as_object().cloned()) {
            sink.lock().unwrap().push(Value::Object(map));
        }
    }
}

/// Every committed `ultron.live` value from now on.
fn live_publications(chat: &ChatHarness) -> Arc<Mutex<Vec<Value>>> {
    let values: Arc<Mutex<Vec<Value>>> = Arc::default();
    let sink = values.clone();
    chat.harness()
        .session()
        .subscribe_commits(move |publication| collect_live_values(publication, &sink))
        .unwrap();
    values
}

fn conversation_tasks(
    chat: &ChatHarness,
    conversation_id: durable::ConversationId,
) -> Vec<durable::TaskRecord> {
    let query = TaskQuery {
        conversation_id: Some(conversation_id),
        ..TaskQuery::default()
    };
    chat.commit(|tx| Ok(tx.scan_tasks(&query, 10, None)?.items))
        .unwrap()
}

fn text_of_value(message: &Value) -> Option<String> {
    <Message as ultron_json::JsonDecode>::from_json(message)
        .ok()
        .and_then(|message| text_of(&message))
}

fn sections(
    setup: &mut Setup,
    render: impl Fn() -> std::result::Result<Vec<(String, String)>, HarnessError>
    + Send
    + Sync
    + 'static,
) {
    setup.sections = Some(Arc::new(move |_, _| {
        Ok(render()?.into_iter().collect::<IndexMap<_, _>>())
    }));
}

fn preamble(setup: &mut Setup, text: &'static str) {
    sections(setup, move || {
        Ok(vec![("preamble".to_owned(), text.to_owned())])
    });
}

fn error_503() -> FauxStep {
    error_message("503 Service Unavailable").into()
}

fn deferred() -> Setup {
    Setup::with(FauxOptions {
        pending_fetches: 0,
        poll_after_ms: Some(60_000),
        ..FauxOptions::default()
    })
}

fn stream_deferred(setup: &Setup) {
    setup.settings(|settings| {
        settings.stream.insert("deferred".into(), json!(true));
    });
}

/// A stream that replaces the faux provider's.
type StreamOverride = Arc<
    dyn Fn(&Cancel, &mut (dyn FnMut(&AssistantMessageEvent) + Send)) -> Result<AssistantMessage>
        + Send
        + Sync,
>;

/// The faux provider with a replaced stream, a failing deferred cancellation, or no models at all.
#[derive(Clone)]
struct Wrapped {
    faux: Faux,
    stream: Option<StreamOverride>,
    cancel_fails: bool,
    no_models: bool,
}

impl Wrapped {
    fn new(faux: &Faux) -> Wrapped {
        Wrapped {
            faux: faux.clone(),
            stream: None,
            cancel_fails: false,
            no_models: false,
        }
    }
}

impl Models for Wrapped {
    fn get_model(&self, provider: &str, model_id: &str) -> Option<Model> {
        if self.no_models {
            return None;
        }
        self.faux.get_model(provider, model_id)
    }

    fn stream(
        &self,
        model: &Model,
        context: &TranscriptContext,
        request: &StreamRequest,
        signal: &Cancel,
        on_event: &mut (dyn FnMut(&AssistantMessageEvent) + Send),
    ) -> Result<AssistantMessage> {
        match &self.stream {
            Some(stream) => stream(signal, on_event),
            None => self.faux.stream(model, context, request, signal, on_event),
        }
    }

    fn fetch_deferred(
        &self,
        model: &Model,
        handle: &DeferredHandle,
        signal: &Cancel,
    ) -> Result<AssistantMessage> {
        self.faux.fetch_deferred(model, handle, signal)
    }

    fn cancel_deferred(
        &self,
        model: &Model,
        handle: &DeferredHandle,
        signal: &Cancel,
    ) -> Result<()> {
        if self.cancel_fails {
            return Err(HarnessError::msg("cancel failed"));
        }
        self.faux.cancel_deferred(model, handle, signal)
    }
}

fn open_wrapped(
    storage: Controlled,
    setup: &Setup,
    models: Wrapped,
) -> (ChatHarness, Conversation) {
    let mut setup = setup.clone();
    setup.models = Some(Arc::new(models));
    open_chat(storage, &setup)
}

/// A partial `text` streamed after an empty start (`started` resolves once it is out), then `end` once `release`
/// resolves (or the signal aborts).
fn short_stream(
    text: &'static str,
    started: Deferred,
    release: Deferred,
    end: impl Fn() -> Result<AssistantMessage> + Send + Sync + 'static,
) -> StreamOverride {
    Arc::new(move |signal, on_event| {
        let mut partial = text_message(text);
        partial.stop_reason = StopReason::Pending;
        if text.is_empty() {
            partial.content.clear();
        }
        on_event(&AssistantMessageEvent::Start { partial });
        started.resolve();
        Cancel::any(&[release.signal(), signal]).signal().wait();
        end()
    })
}

/// Whether a live publication carried the partial `text`.
fn published_partial(values: &Mutex<Vec<Value>>, text: &str) -> bool {
    values
        .lock()
        .unwrap()
        .iter()
        .any(|value| text_of_value(value.at("generation").at("message")).as_deref() == Some(text))
}

#[test]
fn answers_input_and_settles() {
    each_backend(|backend| {
        let mut setup = Setup::new();
        preamble(&mut setup, "You are helpful.");
        setup
            .faux
            .set_responses(vec![text_message("Hello there").into()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        let answer = root
            .commit(|tx| Ok(tx.entry_of("ultron.assistant", settled.answer.unwrap())?))
            .unwrap()
            .unwrap();
        assert_eq!(
            text_of(&first_message(&answer).unwrap()).as_deref(),
            Some("Hello there")
        );
        let entries = root.entries().unwrap();
        assert_eq!(
            kinds(&root),
            ["ultron.user", "ultron.system", "ultron.assistant"]
        );
        assert_eq!(Some(entries[0].id), settled.entry);
        let system = &entries[1].model.as_ref().unwrap()[0];
        assert_eq!(system.at("role").as_str(), Some("system"));
        assert_eq!(system.at("content").as_str(), Some(""));
        assert_eq!(
            system.at("sections"),
            &json!({ "preamble": "You are helpful." })
        );
        assert_eq!(system.at("toolsAdded"), &json!([js(&rlm_tool())]));
        assert!(system.at("timestamp").is_number());
        assert_eq!(live(&chat, root.id), json!({}));
        let tasks = conversation_tasks(&chat, root.id);
        let task = &tasks[0];
        assert_eq!(task.kind, "ultron.generation");
        // Entries written by the generation are attributed to it; the admitted user entry is not task work.
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.by_task_id)
                .collect::<Vec<_>>(),
            [None, Some(task.id), Some(task.id)]
        );
        let outcome = json!({
            "status": "completed",
            "result": { "entryId": settled.answer.unwrap().0 }
        });
        assert_eq!(
            js(&task.state),
            json!({ "status": "terminal", "outcome": outcome })
        );
        chat.close().unwrap();
    });
}

#[test]
fn stores_partials_as_deltas_and_base() {
    each_backend(|backend| {
        let setup = Setup::with(FauxOptions {
            tokens_per_second: Some(200.0),
            token_size: Some(1),
            ..FauxOptions::default()
        });
        setup
            .faux
            .set_responses(vec![text_message(&"w".repeat(200)).into()]);

        let storage = Controlled::new(backend);
        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        root.submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();

        let commits = storage.commits();
        let live_id = commits
            .iter()
            .flatten()
            .find_map(|write| match write {
                StorageWrite::DocumentCreate { record, .. } if record.kind == "ultron.live" => {
                    Some(record.id)
                }
                _ => None,
            })
            .unwrap();
        let contents: Vec<&str> = commits
            .iter()
            .flatten()
            .filter_map(|write| match write {
                StorageWrite::DocumentChange { id, content } if *id == live_id => {
                    Some(match content {
                        DocumentContent::Base { .. } => "base",
                        DocumentContent::Delta { .. } => "delta",
                    })
                }
                _ => None,
            })
            .collect();
        // Streaming writes deltas; the commit that settles the answer clears generation and writes a base.
        assert!(contents.contains(&"delta"), "{contents:?}");
        assert_eq!(contents.last(), Some(&"base"));
        chat.close().unwrap();
    });
}

#[test]
fn ends_run_when_input_already_settled() {
    each_backend(|backend| {
        let setup = Setup::new();
        let (busy, reached) = unanswered();
        setup.faux.set_responses(vec![busy]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        reached.wait();
        root.commit(|tx| {
            tx.settle_submission(
                submission.id,
                durable::SubmissionSettlement::Unanswered {
                    reason: "withdrawn".into(),
                    detail: None,
                },
            );
            Ok(())
        })
        .unwrap();
        let task = run_task(&chat, &root);
        chat.abort_task(task, &bg()).unwrap();
        assert_eq!(
            js(&chat.wait_for_task(task, &bg()).unwrap().state).at("outcome"),
            &json!({ "status": "aborted" })
        );
        assert_matches(
            &status(&submission),
            json!({ "status": "unanswered", "reason": "withdrawn" }),
        );
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    });
}

#[test]
fn fails_with_no_model_when_missing() {
    each_backend(|backend| {
        let (chat, root) = open_chat(Controlled::new(backend), &Setup::new());
        let plain = chat
            .create_conversation(ConversationOwnership::Ownerless, None)
            .unwrap();
        chat.resume().unwrap();
        let unset = plain
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_matches(
            &record(&unset),
            json!({ "status": "unanswered", "reason": "no_model" }),
        );

        root.configure(&AgentChange::model(ModelRef::new("faux", "missing")))
            .unwrap();
        let unknown = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_matches(
            &record(&unknown),
            json!({ "status": "unanswered", "reason": "no_model" }),
        );
        assert!(unknown.entry.is_some());
        assert_eq!(kinds(&root), ["ultron.user"]);
        let tasks = conversation_tasks(&chat, root.id);
        let error = json!({
            "message": "Model faux/missing is not available",
            "detail": { "reason": "no_model" }
        });
        assert_eq!(
            js(&tasks[0].state),
            json!({
                "status": "terminal",
                "outcome": { "status": "failed", "error": error },
            })
        );
        assert_eq!(live(&chat, root.id), json!({}));
        assert_eq!(live(&chat, plain.id), json!({}));
        chat.close().unwrap();
    });
}

#[test]
fn retries_after_backoff_then_answers() {
    each_backend(|backend| {
        let mut setup = Setup::new();
        preamble(&mut setup, "p");
        setup
            .faux
            .set_responses(vec![error_503(), text_message("recovered").into()]);
        setup.settings(|settings| {
            settings.retry.max_retries = 3;
            settings.retry.base_delay_ms = 1;
        });
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let values = live_publications(&chat);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        let entries = root.entries().unwrap();
        assert_eq!(
            kinds(&root),
            [
                "ultron.user",
                "ultron.system",
                "ultron.assistant",
                "ultron.assistant"
            ]
        );
        assert_eq!(
            entries[2].model.as_ref().unwrap()[0]
                .at("stopReason")
                .as_str(),
            Some("error")
        );
        let values = values.lock().unwrap();
        assert!(values.iter().any(
            |value| value.at("generation").at("retry").at("error").as_str()
                == Some("503 Service Unavailable")
        ));
        assert!(
            values
                .iter()
                .any(|value| value.at("generation").at("attempt").as_u64() == Some(2))
        );
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    });
}

#[test]
fn fails_when_retries_exhausted() {
    each_backend(|backend| {
        let setup = Setup::new();
        setup
            .faux
            .set_responses(vec![error_503(), error_503(), text_message("never").into()]);
        setup.settings(|settings| {
            settings.retry.max_retries = 1;
            settings.retry.base_delay_ms = 1;
        });
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_matches(
            &record(&settled),
            json!({ "status": "unanswered", "reason": "model_error", "detail": "503 Service Unavailable" }),
        );
        assert_eq!(
            kinds(&root),
            [
                "ultron.user",
                "ultron.system",
                "ultron.assistant",
                "ultron.assistant"
            ]
        );
        assert_eq!(setup.faux.pending(), 1);
        chat.close().unwrap();
    });
}

#[test]
fn fails_without_retry_when_disabled() {
    each_backend(|backend| {
        let setup = Setup::new();
        setup
            .faux
            .set_responses(vec![error_503(), text_message("never").into()]);
        setup.settings(|settings| settings.retry.enabled = false);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_matches(
            &record(&settled),
            json!({ "status": "unanswered", "reason": "model_error" }),
        );
        assert_eq!(setup.faux.call_count(), 1);
        chat.close().unwrap();
    });
}

#[test]
fn reports_section_failures() {
    each_backend(|backend| {
        let mut setup = Setup::new();
        sections(&mut setup, || Err(HarnessError::msg("section failed")));
        setup.faux.set_responses(vec![text_message("ok").into()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        assert!(
            setup
                .reports()
                .contains(&HarnessError::msg("section failed"))
        );
        // No section was rendered; the baseline still declares the REPL tool.
        let system = root.entries().unwrap()[1].model.clone().unwrap()[0].clone();
        assert!(system.get("sections").is_none());
        chat.close().unwrap();
    });
}

#[test]
fn fails_non_retryable_without_retry() {
    each_backend(|backend| {
        let setup = Setup::new();
        setup.faux.set_responses(vec![
            error_message("Invalid request").into(),
            text_message("never").into(),
        ]);

        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();

        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();

        assert_matches(
            &record(&settled),
            json!({ "status": "unanswered", "reason": "model_error", "detail": "Invalid request" }),
        );
        let task = run_task_of(&chat, &root);
        let error = json!({
            "message": "Invalid request",
            "detail": { "reason": "model_error" }
        });
        assert_matches(
            &js(&task.state),
            json!({ "outcome": { "status": "failed", "error": error } }),
        );
        chat.close().unwrap();
    });
}

fn run_task_of(chat: &ChatHarness, conversation: &Conversation) -> durable::TaskRecord {
    chat.commit(|tx| {
        Ok(tx
            .scan_tasks(
                &TaskQuery {
                    conversation_id: Some(conversation.id),
                    ..TaskQuery::default()
                },
                10,
                None,
            )?
            .items
            .remove(0))
    })
    .unwrap()
}

#[test]
fn polls_deferred_until_ready() {
    each_backend(|backend| {
        let setup = Setup::with(FauxOptions {
            pending_fetches: 1,
            poll_after_ms: Some(1),
            ..FauxOptions::default()
        });
        setup
            .faux
            .set_responses(vec![text_message("deferred answer").into()]);
        stream_deferred(&setup);

        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let values = live_publications(&chat);
        chat.resume().unwrap();

        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        assert_eq!(setup.faux.deferred_fetch_count(), 2);

        let polls: Vec<u64> = values
            .lock()
            .unwrap()
            .iter()
            .filter_map(|value| value.at("generation").at("deferred").at("pollAt").as_u64())
            .collect();
        assert_eq!(polls.len(), 2);
        assert!(polls[1] > polls[0]);

        let answer = root
            .commit(|tx| Ok(tx.entry_of("ultron.assistant", settled.answer.unwrap())?))
            .unwrap()
            .unwrap();
        assert_eq!(
            text_of(&first_message(&answer).unwrap()).as_deref(),
            Some("deferred answer")
        );
        chat.close().unwrap();
    });
}

#[test]
fn converts_partial_on_stream_abort() {
    each_backend(|backend| {
        let setup = Setup::with(FauxOptions {
            tokens_per_second: Some(20.0),
            token_size: Some(1),
            ..FauxOptions::default()
        });
        setup
            .faux
            .set_responses(vec![text_message(&"x".repeat(400)).into()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        let task = run_task(&chat, &root);
        eventually(|| text_of_value(live(&chat, root.id).at("generation").at("message")).is_some());
        let partial = text_of_value(live(&chat, root.id).at("generation").at("message")).unwrap();
        assert_eq!(chat.abort_task(task, &bg()).unwrap(), AbortResult::Marked);
        assert_matches(
            &record(&submission.wait(&bg()).unwrap()),
            json!({ "status": "unanswered", "reason": "aborted" }),
        );
        let entries = root.entries().unwrap();
        assert_eq!(
            kinds(&root),
            ["ultron.user", "ultron.system", "ultron.assistant"]
        );
        let converted = entries[2].model.clone().unwrap()[0].clone();
        assert_eq!(converted.at("stopReason").as_str(), Some("aborted"));
        assert!(text_of_value(&converted).unwrap().starts_with(&partial));
        assert_eq!(live(&chat, root.id), json!({}));
        assert_eq!(
            js(&chat.wait_for_task(task, &bg()).unwrap().state).at("outcome"),
            &json!({ "status": "aborted" })
        );
        chat.close().unwrap();
    });
}

#[test]
fn cancels_deferred_on_poll_abort() {
    each_backend(|backend| {
        let setup = Setup::with(FauxOptions {
            pending_fetches: 100,
            poll_after_ms: Some(60_000),
            ..FauxOptions::default()
        });
        setup.faux.set_responses(vec![text_message("never").into()]);
        stream_deferred(&setup);

        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();

        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        let task = run_task(&chat, &root);
        eventually(|| {
            !live(&chat, root.id)
                .at("generation")
                .at("deferred")
                .is_null()
        });

        chat.abort_task(task, &bg()).unwrap();
        assert_matches(
            &record(&submission.wait(&bg()).unwrap()),
            json!({ "status": "unanswered", "reason": "aborted" }),
        );
        assert_eq!(setup.faux.cancelled_deferred().len(), 1);
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    });
}

#[test]
fn reports_failed_deferred_cancel() {
    each_backend(|backend| {
        let setup = Setup::with(FauxOptions {
            pending_fetches: 100,
            poll_after_ms: Some(60_000),
            ..FauxOptions::default()
        });
        setup.faux.set_responses(vec![text_message("never").into()]);
        stream_deferred(&setup);

        let mut models = Wrapped::new(&setup.faux);
        models.cancel_fails = true;
        let (chat, root) = open_wrapped(Controlled::new(backend), &setup, models);
        chat.resume().unwrap();

        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        let task = run_task(&chat, &root);
        eventually(|| {
            !live(&chat, root.id)
                .at("generation")
                .at("deferred")
                .is_null()
        });

        chat.abort_task(task, &bg()).unwrap();
        assert_matches(
            &record(&submission.wait(&bg()).unwrap()),
            json!({ "status": "unanswered", "reason": "aborted" }),
        );
        assert!(
            setup
                .reports()
                .contains(&HarnessError::msg("cancel failed"))
        );
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    });
}

fn options_seen(seen: &Arc<Mutex<Vec<StreamRequest>>>, reply: &'static str) -> FauxStep {
    let seen = seen.clone();
    FauxStep::factory(move |_, request, _| {
        seen.lock().unwrap().push(request.clone());
        Ok(text_message(reply))
    })
}

#[test]
fn forwards_stream_options_and_thinking() {
    each_backend(|backend| {
        let setup = Setup::new();
        let seen: Arc<Mutex<Vec<StreamRequest>>> = Arc::default();
        setup
            .faux
            .set_responses(vec![options_seen(&seen, "a"), options_seen(&seen, "b")]);
        setup.settings(|settings| {
            settings.stream = json!({ "timeoutMs": 1234, "headers": { "x-test": "1" } })
                .as_object()
                .unwrap()
                .clone();
        });
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        root.configure(&AgentChange {
            model: None,
            thinking_level: Some(Some("high".into())),
        })
        .unwrap();
        chat.resume().unwrap();
        root.submit(SubmissionDraft::input("one"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        // Both are read at the next preparation: the thinking level from ultron.agent, the stream options live from settings.
        root.configure(&AgentChange {
            model: None,
            thinking_level: Some(None),
        })
        .unwrap();
        setup.settings(|settings| {
            settings.stream = json!({ "timeoutMs": 99 }).as_object().unwrap().clone()
        });
        root.submit(SubmissionDraft::input("two"))
            .unwrap()
            .wait(&bg())
            .unwrap();

        let session_id = chat
            .snapshot(&PROVIDER, Owner::Conversation(root.id))
            .unwrap()
            .unwrap()
            .at("sessionId")
            .as_str()
            .unwrap()
            .to_owned();

        let seen = seen.lock().unwrap();
        assert_eq!(
            Value::Object(seen[0].options.clone()),
            json!({ "timeoutMs": 1234, "headers": { "x-test": "1" } })
        );
        assert_eq!(seen[0].reasoning.as_deref(), Some("high"));
        assert_eq!(seen[0].session_id.as_deref(), Some(session_id.as_str()));
        let simple = seen[0].simple_options();
        assert_eq!(simple.base.timeout_ms, Some(1234));
        assert_eq!(simple.reasoning.as_deref(), Some("high"));
        assert!(seen[1].reasoning.is_none());
        assert_eq!(
            Value::Object(seen[1].options.clone()),
            json!({ "timeoutMs": 99 })
        );
        assert_eq!(seen[1].session_id.as_deref(), Some(session_id.as_str()));
        chat.close().unwrap();
    });
}

fn last_user_text(context: &TranscriptContext) -> String {
    context
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::User(_) => text_of(message),
            _ => None,
        })
        .unwrap_or_default()
}

#[test]
fn keeps_provider_session_ids_local() {
    each_backend(|backend| {
        let setup = Setup::new();
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let capture = || {
            let seen = seen.clone();
            FauxStep::factory(move |context, request, _| {
                let text = last_user_text(context);
                let sid = request.session_id.clone().unwrap_or_default();
                seen.lock().unwrap().push((text.clone(), sid));
                Ok(text_message(&format!("answer:{text}")))
            })
        };
        setup
            .faux
            .set_responses(vec![capture(), capture(), capture(), capture()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let child = chat
            .create_conversation(
                ConversationOwnership::Ownerless,
                Some(&AgentChange::model(Faux::model_ref())),
            )
            .unwrap();
        chat.resume().unwrap();
        for round in ["first", "second"] {
            let waits: Vec<_> = [&root, &child]
                .iter()
                .enumerate()
                .map(|(index, conversation)| {
                    conversation
                        .submit(SubmissionDraft::input(format!("{round}-{index}")))
                        .unwrap()
                })
                .collect();
            for submission in waits {
                submission.wait(&bg()).unwrap();
            }
        }
        let id = |conversation: &Conversation| {
            chat.snapshot(&PROVIDER, Owner::Conversation(conversation.id))
                .unwrap()
                .unwrap()
                .at("sessionId")
                .as_str()
                .unwrap()
                .to_owned()
        };

        let (root_id, child_id) = (id(&root), id(&child));
        assert_ne!(root_id, child_id);

        let seen = seen.lock().unwrap();
        let of = |text: &str| -> Vec<String> {
            seen.iter()
                .filter(|(each, _)| each == text)
                .map(|(_, id)| id.clone())
                .collect()
        };

        assert_eq!(of("first-0"), std::slice::from_ref(&root_id));
        assert_eq!(of("second-0"), [root_id]);
        assert_eq!(of("first-1"), std::slice::from_ref(&child_id));
        assert_eq!(of("second-1"), [child_id]);
        chat.close().unwrap();
    });
}

fn is_uuid_v7(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    let hex = |part: &str| {
        part.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[2].starts_with('7')
        && parts[3].len() == 4
        && matches!(parts[3].as_bytes().first(), Some(b'8' | b'9' | b'a' | b'b'))
        && parts[4].len() == 12
        && parts.iter().all(|part| hex(part))
}

#[test]
fn persists_provider_state_for_legacy() {
    each_backend(|backend| {
        let setup = Setup::new();
        let sent: Arc<Mutex<Option<String>>> = Arc::default();
        let sink = sent.clone();
        setup
            .faux
            .set_responses(vec![FauxStep::factory(move |_, request, _| {
                *sink.lock().unwrap() = request.session_id.clone();
                Ok(text_message("ok"))
            })]);
        let storage = Controlled::new(backend);
        // A conversation created before `ultron.provider` existed has every other built-in document.
        let legacy = durable::Session::new(storage.clone());
        legacy
            .commit(|tx| {
                let root = tx.create_root_conversation()?;
                for doc in [&LIVE, &INBOX, &USAGE, &AGENT] {
                    tx.doc(doc, Owner::Conversation(root.id))?;
                }
                Ok(())
            })
            .unwrap();
        legacy.close().unwrap();
        let (chat, root) = open_chat(storage.reopen(), &setup);
        root.configure(&AgentChange::model(Faux::model_ref()))
            .unwrap();
        assert!(
            chat.snapshot(&PROVIDER, Owner::Conversation(root.id))
                .unwrap()
                .is_none()
        );

        chat.resume().unwrap();
        root.submit(SubmissionDraft::input("legacy"))
            .unwrap()
            .wait(&bg())
            .unwrap();

        let stored = chat
            .snapshot(&PROVIDER, Owner::Conversation(root.id))
            .unwrap()
            .unwrap();
        let id = stored.at("sessionId").as_str().unwrap();

        assert!(is_uuid_v7(id), "{id}");
        assert_eq!(sent.lock().unwrap().as_deref(), Some(id));
        chat.close().unwrap();
    });
}

#[test]
fn reads_settings_at_every_decision() {
    each_backend(|backend| {
        let setup = Setup::new();
        let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (first, second) = (seen.clone(), seen.clone());
        let live_settings = setup.settings.clone();
        setup.settings(|settings| {
            settings.retry.base_delay_ms = 1;
            settings.stream = json!({ "timeoutMs": 111 }).as_object().unwrap().clone();
        });
        setup.faux.set_responses(vec![
            FauxStep::factory(move |_, request, _| {
                first
                    .lock()
                    .unwrap()
                    .push(request.options.at("timeoutMs").clone());
                // The user changes the setting while the first attempt runs.
                live_settings.lock().unwrap().stream =
                    json!({ "timeoutMs": 222 }).as_object().unwrap().clone();
                Ok(error_message("503 Service Unavailable"))
            }),
            FauxStep::factory(move |_, request, _| {
                second
                    .lock()
                    .unwrap()
                    .push(request.options.at("timeoutMs").clone());
                Ok(text_message("ok"))
            }),
        ]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        chat.resume().unwrap();
        let settled = root
            .submit(SubmissionDraft::input("hi"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        // The retry prepares again, so it resolves the settings again and sends the new timeout.
        assert_eq!(*seen.lock().unwrap(), [json!(111), json!(222)]);
        chat.close().unwrap();
    });
}

#[test]
fn retry_backoff_doubles_to_cap() {
    let settings = Settings::default();
    // retryDelayMs: baseDelayMs * 2^(attempt-1), capped at maxAgentDelayMs.
    assert_eq!(
        [1, 2, 3, 10].map(|attempt| settings.retry.delay_ms(attempt)),
        [2000, 4000, 8000, 60_000]
    );
}

#[test]
fn commits_partials_at_interval() {
    // `expected`: wait for the partial's publication before the stream ends; otherwise end it a settle after the
    // partial was streamed (an interval of an hour cannot pass during the settle, however slow the machine).
    let published = |interval: u64, expected: bool| -> bool {
        let setup = Setup::new();
        setup.settings(|settings| settings.partial_interval_ms = interval);
        let mut models = Wrapped::new(&setup.faux);
        let (started, release) = (Deferred::new(), Deferred::new());
        models.stream = Some(short_stream(
            "partial",
            started.clone(),
            release.clone(),
            || Ok(text_message("final")),
        ));
        let (chat, root) = open_wrapped(Controlled::new(Backend::Memory), &setup, models);
        let values = live_publications(&chat);
        chat.resume().unwrap();
        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        if expected {
            eventually(|| published_partial(&values, "partial"));
        } else {
            started.wait();
            flush();
        }
        release.resolve();
        let settled = submission.wait(&bg()).unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        chat.close().unwrap();
        published_partial(&values, "partial")
    };
    assert!(published(100, true));
    assert!(!published(3_600_000, false));
}

#[test]
fn renders_sections_per_conversation() {
    each_backend(|backend| {
        let mut setup = Setup::new();
        let sub: Arc<Mutex<Option<durable::ConversationId>>> = Arc::default();
        let which = sub.clone();
        setup.sections = Some(Arc::new(move |conversation, _| {
            let mut sections = IndexMap::new();
            let is_sub = *which.lock().unwrap() == Some(conversation);
            sections.insert(
                "cwd".into(),
                format!("<cwd>\n{}\n</cwd>", if is_sub { "/sub" } else { "/repo" }),
            );
            if !is_sub {
                sections.insert(
                    "agents".into(),
                    "<agents>\nRead AGENTS.md\n</agents>".into(),
                );
            }
            Ok(sections)
        }));
        setup
            .faux
            .set_responses(vec![text_message("a").into(), text_message("b").into()]);
        let (chat, root) = open_chat(Controlled::new(backend), &setup);
        let child = chat
            .create_conversation(
                ConversationOwnership::Ownerless,
                Some(&AgentChange::model(Faux::model_ref())),
            )
            .unwrap();
        *sub.lock().unwrap() = Some(child.id);
        chat.resume().unwrap();
        root.submit(SubmissionDraft::input("one"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        child
            .submit(SubmissionDraft::input("two"))
            .unwrap()
            .wait(&bg())
            .unwrap();
        let system = |conversation: &Conversation| {
            conversation
                .entries()
                .unwrap()
                .into_iter()
                .find(|entry| entry.kind == "ultron.system")
                .unwrap()
                .model
                .unwrap()[0]
                .clone()
        };
        assert_eq!(
            system(&root).at("sections"),
            &json!({ "cwd": "<cwd>\n/repo\n</cwd>", "agents": "<agents>\nRead AGENTS.md\n</agents>" })
        );
        assert_eq!(
            system(&child).at("sections"),
            &json!({ "cwd": "<cwd>\n/sub\n</cwd>" })
        );
        chat.close().unwrap();
    });
}

#[test]
fn no_partial_for_empty_start_deferred() {
    each_backend(|backend| {
        let setup = Setup::new();
        let mut models = Wrapped::new(&setup.faux);
        let (started, release) = (Deferred::new(), Deferred::new());
        models.stream = Some(short_stream("", started.clone(), release.clone(), || {
            let mut deferred = message(Vec::new(), StopReason::Deferred);
            deferred.deferred = Some(DeferredHandle {
                provider: "faux".into(),
                model_id: "faux-1".into(),
                api: "faux".into(),
                id: "handle-1".into(),
                expires_at: None,
                poll_after_ms: Some(60_000),
                data: None,
            });
            Ok(deferred)
        }));
        let (chat, root) = open_wrapped(Controlled::new(backend), &setup, models);
        let values = live_publications(&chat);
        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        // A settle after the empty start gives a wrong empty partial a chance to be published.
        started.wait();
        flush();
        release.resolve();
        eventually(|| {
            !live(&chat, root.id)
                .at("generation")
                .at("deferred")
                .is_null()
        });
        assert!(
            !values
                .lock()
                .unwrap()
                .iter()
                .any(|value| !value.at("generation").at("message").is_null())
        );
        chat.abort_task(run_task(&chat, &root), &bg()).unwrap();
        assert_matches(
            &record(&submission.wait(&bg()).unwrap()),
            json!({ "status": "unanswered", "reason": "aborted" }),
        );
        assert_eq!(kinds(&root), ["ultron.user", "ultron.system"]);
        chat.close().unwrap();
    });
}

#[test]
fn faults_run_and_converts_partial() {
    each_backend(|backend| {
        let setup = Setup::new();
        let mut models = Wrapped::new(&setup.faux);
        let release = Deferred::new();
        models.stream = Some(short_stream(
            "partial",
            Deferred::new(),
            release.clone(),
            || Err(HarnessError::msg("transport returned a malformed response")),
        ));

        let (chat, root) = open_wrapped(Controlled::new(backend), &setup, models);
        let values = live_publications(&chat);
        chat.resume().unwrap();

        let submission = root.submit(SubmissionDraft::input("hi")).unwrap();
        eventually(|| published_partial(&values, "partial"));
        release.resolve();
        let settled = submission.wait(&bg()).unwrap();
        assert_matches(
            &record(&settled),
            json!({ "status": "unanswered", "reason": "faulted" }),
        );
        assert!(
            settled
                .detail
                .as_ref()
                .and_then(Value::as_str)
                .is_some_and(|detail| detail.contains("malformed response"))
        );
        assert!(values.lock().unwrap().iter().any(|value| {
            text_of_value(value.at("generation").at("message")).as_deref() == Some("partial")
        }));
        let entries = root.entries().unwrap();
        assert_eq!(
            kinds(&root),
            ["ultron.user", "ultron.system", "ultron.assistant"]
        );
        let converted = entries[2].model.clone().unwrap()[0].clone();
        assert_matches(
            &converted,
            json!({ "role": "assistant", "stopReason": "aborted" }),
        );
        assert_eq!(text_of_value(&converted).as_deref(), Some("partial"));
        assert_eq!(live(&chat, root.id), json!({}));
        assert_matches(
            &js(&run_task_of(&chat, &root).state),
            json!({ "status": "terminal", "outcome": { "status": "faulted" } }),
        );
        chat.close().unwrap();
    });
}

fn seed_newer_run(
    chat: &ChatHarness,
    root_id: durable::ConversationId,
    newer: &TaskDefinition,
) -> (TaskId, durable::SubmissionId) {
    chat.commit(|tx| {
        let draft = EntryDraft {
            model: Some(vec![
                json!({ "role": "user", "content": "hi", "timestamp": 1 }),
            ]),
            ..EntryDraft::new("ultron.user")
        };
        let entry = tx.append_entry(root_id, draft)?;
        let submission = tx.create_submission(SubmissionCreate {
            conversation_id: root_id,
            request_id: None,
            kind: SubmissionType::Input,
            status: SubmissionStatus::Placed,
            entry: Some(entry.id),
            answer: None,
            reason: None,
            detail: None,
        })?;
        let options = TaskOptions {
            conversation_id: Some(root_id),
            ..TaskOptions::default()
        };
        let task = tx.create_task(newer, json!({}), options)?;
        let live = tx.doc(&LIVE, Owner::Conversation(root_id))?;
        let run = json!({ "taskId": task.0, "inputs": [submission.id.0] });
        live.set(&[chord_delta::Seg::from("run")], run)
            .map_err(|error| HarnessError::msg(error.to_string()))?;
        Ok((task, submission.id))
    })
    .unwrap()
}

#[test]
fn orphans_blocked_run_with_cleanup() {
    each_backend(|backend| {
        let (chat, root) = open_chat(Controlled::new(backend), &Setup::new());
        // A run whose task was stored by a newer generation definition this process cannot run.
        let newer = TaskDefinition::new(
            "ultron.generation",
            2,
            |_| json!({ "phase": "prepare", "attempt": 1 }),
        );
        let (task, submission) = seed_newer_run(&chat, root.id, &newer);
        chat.resume().unwrap();
        let busy = root
            .submit(SubmissionDraft::input("busy").when_busy(harness::chat::WhenBusy::Reject))
            .err()
            .unwrap();
        assert!(busy.message().contains("is busy"));
        assert_eq!(chat.abort_task(task, &bg()).unwrap(), AbortResult::Marked);
        assert_eq!(
            js(&chat.wait_for_task(task, &bg()).unwrap().state).at("outcome"),
            &json!({ "status": "orphaned", "reason": "task_too_old" })
        );
        assert_matches(
            &status(&chat.submission(submission).unwrap().unwrap()),
            json!({ "status": "unanswered", "reason": "task_too_old" }),
        );
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    });
}

// ─── recovery ──────────────────────────────────────────────────────────────────

#[test]
fn recovery_reruns_interrupted_prepare() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let mut setup = Setup::new();
        let reached = Deferred::new();
        let block = Arc::new(Mutex::new(true));
        let (signal_reached, blocking) = (reached.clone(), block);
        setup.sections = Some(Arc::new(move |_, signal| {
            let first = std::mem::replace(&mut *blocking.lock().unwrap(), false);
            if first {
                signal_reached.resolve();
                return Err(signal.wait());
            }
            Ok(IndexMap::from_iter([(
                "preamble".to_owned(),
                "p".to_owned(),
            )]))
        }));
        setup
            .faux
            .set_responses(vec![text_message("answer").into()]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        let id = root.submit(SubmissionDraft::input("hi")).unwrap().id;
        reached.wait();
        let task = run_task(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_eq!(
            checkpoint(&chat, task),
            json!({ "phase": "prepare", "attempt": 1 })
        );
        chat.resume().unwrap();
        assert_eq!(
            chat.submission(id)
                .unwrap()
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );
        assert_eq!(
            kinds(&root),
            ["ultron.user", "ultron.system", "ultron.assistant"]
        );
        chat.close().unwrap();
    }
}

fn capture_request_step(
    sent_sink: Arc<Mutex<Vec<Vec<String>>>>,
    timeout_sink: Arc<Mutex<Vec<Value>>>,
) -> FauxStep {
    FauxStep::factory(move |context, request, _| {
        let roles = context
            .messages
            .iter()
            .map(|message| js(message).at("role").as_str().unwrap().to_owned())
            .collect();
        sent_sink.lock().unwrap().push(roles);
        timeout_sink
            .lock()
            .unwrap()
            .push(request.options.at("timeoutMs").clone());
        Ok(text_message("answer"))
    })
}

#[test]
fn recovery_resends_pinned_request() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let mut setup = Setup::new();
        preamble(&mut setup, "p");
        let reached = Deferred::new();
        let signal_reached = reached.clone();
        let sent: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let timeouts: Arc<Mutex<Vec<Value>>> = Arc::default();

        setup.faux.set_responses(vec![
            FauxStep::factory(move |_, _, signal| {
                signal_reached.resolve();
                Err(signal.wait())
            }),
            capture_request_step(sent.clone(), timeouts.clone()),
        ]);

        let (chat, root) = open_chat(storage.clone(), &setup);
        setup.settings(|settings| {
            settings.stream = json!({ "timeoutMs": 1234 }).as_object().unwrap().clone()
        });
        chat.resume().unwrap();

        let id = root.submit(SubmissionDraft::input("hi")).unwrap().id;
        reached.wait();
        let task = run_task(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_matches(
            &checkpoint(&chat, task),
            json!({
                "phase": "request",
                "attempt": 1,
                "thinkingLevel": "off",
                "streamOptions": { "timeoutMs": 1234 }
            }),
        );
        // The resend uses the pinned request, not options changed after preparation.
        setup.settings(|settings| {
            settings.stream = json!({ "timeoutMs": 999 }).as_object().unwrap().clone()
        });
        assert_matches(
            &live(&chat, root.id),
            json!({ "generation": { "attempt": 1 } }),
        );
        chat.resume().unwrap();
        assert_eq!(
            chat.submission(id)
                .unwrap()
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );
        assert_eq!(
            *sent.lock().unwrap(),
            vec![vec!["system".to_owned(), "user".to_owned()]]
        );
        assert_eq!(*timeouts.lock().unwrap(), vec![json!(1234)]);
        assert_eq!(
            kinds(&root),
            ["ultron.user", "ultron.system", "ultron.assistant"]
        );
        chat.close().unwrap();
    }
}

#[test]
fn recovery_converts_partial_on_reopen() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let slow = Setup::with(FauxOptions {
            tokens_per_second: Some(20.0),
            token_size: Some(1),
            ..FauxOptions::default()
        });
        slow.faux
            .set_responses(vec![text_message(&"z".repeat(400)).into()]);
        let (chat, root) = open_chat(storage.clone(), &slow);
        chat.resume().unwrap();
        let id = root.submit(SubmissionDraft::input("hi")).unwrap().id;
        let mut watched = None;
        eventually(|| {
            watched = text_of_value(live(&chat, root.id).at("generation").at("message"));
            watched.is_some()
        });
        chat.close().unwrap();

        let setup = Setup::new();
        let sent: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
        let sink = sent.clone();
        setup
            .faux
            .set_responses(vec![FauxStep::factory(move |context, _, _| {
                sink.lock().unwrap().push(
                    context
                        .messages
                        .iter()
                        .map(|message| js(message).at("role").as_str().unwrap().to_owned())
                        .collect(),
                );
                Ok(text_message("answer"))
            })]);
        let (chat, root) = open_chat(storage.reopen(), &setup);
        let partial = text_of_value(live(&chat, root.id).at("generation").at("message")).unwrap();
        // Everything observers saw before the crash is durable.
        assert!(partial.starts_with(watched.as_deref().unwrap()));
        chat.resume().unwrap();
        assert_eq!(
            chat.submission(id)
                .unwrap()
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );
        assert_eq!(
            *sent.lock().unwrap(),
            vec![vec!["system".to_owned(), "user".to_owned()]]
        );
        let entries = root.entries().unwrap();
        assert_eq!(
            kinds(&root),
            [
                "ultron.user",
                "ultron.system",
                "ultron.assistant",
                "ultron.assistant"
            ]
        );
        let converted = entries[2].model.clone().unwrap()[0].clone();
        assert_eq!(converted.at("stopReason").as_str(), Some("aborted"));
        assert_eq!(text_of_value(&converted).as_deref(), Some(partial.as_str()));
        assert_eq!(live(&chat, root.id), json!({}));
        chat.close().unwrap();
    }
}

#[test]
fn recovery_resumes_retry_backoff() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = Setup::new();
        setup.fix_clock(1_000);
        setup
            .faux
            .set_responses(vec![error_503(), text_message("recovered").into()]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        setup.settings(|settings| {
            settings.retry.max_retries = 2;
            settings.retry.base_delay_ms = 60_000;
        });
        let id = root.submit(SubmissionDraft::input("hi")).unwrap().id;
        eventually(|| !live(&chat, root.id).at("generation").at("retry").is_null());
        let task = run_task(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_eq!(
            checkpoint(&chat, task),
            json!({ "phase": "retry", "attempt": 1, "until": 61_000 })
        );
        let retry = json!({ "at": 61_000, "error": "503 Service Unavailable" });
        assert_eq!(
            live(&chat, root.id),
            json!({
                "run": { "taskId": task.0, "inputs": [id.0] },
                "generation": { "attempt": 1, "retry": retry },
            })
        );
        setup.fix_clock(61_000);
        chat.resume().unwrap();
        assert_eq!(
            chat.submission(id)
                .unwrap()
                .unwrap()
                .wait(&bg())
                .unwrap()
                .status,
            SubmissionStatus::Done
        );
        assert_eq!(
            kinds(&root),
            [
                "ultron.user",
                "ultron.system",
                "ultron.assistant",
                "ultron.assistant"
            ]
        );
        chat.close().unwrap();
    }
}

#[test]
fn recovery_resumes_deferred_poll() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = deferred();
        setup.fix_clock(1_000);
        setup
            .faux
            .set_responses(vec![text_message("deferred answer").into()]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        stream_deferred(&setup);
        let id = root.submit(SubmissionDraft::input("hi")).unwrap().id;
        eventually(|| {
            !live(&chat, root.id)
                .at("generation")
                .at("deferred")
                .is_null()
        });
        let task = run_task(&chat, &root);
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_matches(
            &checkpoint(&chat, task),
            json!({ "phase": "poll", "attempt": 1, "pollAt": 61_000 }),
        );
        setup.fix_clock(61_000);
        chat.resume().unwrap();
        let submission = chat.submission(id).unwrap().unwrap();
        let settled = submission.wait(&bg()).unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);
        let answer = root
            .commit(|tx| Ok(tx.entry_of("ultron.assistant", settled.answer.unwrap())?))
            .unwrap()
            .unwrap();
        assert_eq!(
            text_of(&first_message(&answer).unwrap()).as_deref(),
            Some("deferred answer")
        );
        assert_eq!(setup.faux.deferred_fetch_count(), 1);
        chat.close().unwrap();
    }
}

#[test]
fn recovery_fails_no_model_on_reopen() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let setup = deferred();
        let (busy, reached) = unanswered();
        setup
            .faux
            .set_responses(vec![busy, text_message("deferred").into()]);
        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        let requesting = root.submit(SubmissionDraft::input("one")).unwrap().id;
        reached.wait();
        chat.close().unwrap();

        // Reopened without the faux provider: the request's pinned model is unknown.
        let mut empty = Wrapped::new(&setup.faux);
        empty.no_models = true;
        let (chat, _) = open_wrapped(storage.reopen(), &setup, empty.clone());
        chat.resume().unwrap();
        assert_matches(
            &record(
                &chat
                    .submission(requesting)
                    .unwrap()
                    .unwrap()
                    .wait(&bg())
                    .unwrap(),
            ),
            json!({ "status": "unanswered", "reason": "no_model" }),
        );
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        stream_deferred(&setup);
        chat.resume().unwrap();
        let polling = root.submit(SubmissionDraft::input("two")).unwrap().id;
        eventually(|| {
            !live(&chat, root.id)
                .at("generation")
                .at("deferred")
                .is_null()
        });
        chat.close().unwrap();

        let (chat, _) = open_wrapped(storage.reopen(), &setup, empty);
        chat.resume().unwrap();
        assert_matches(
            &record(
                &chat
                    .submission(polling)
                    .unwrap()
                    .unwrap()
                    .wait(&bg())
                    .unwrap(),
            ),
            json!({ "status": "unanswered", "reason": "no_model" }),
        );
        chat.close().unwrap();
    }
}

#[test]
fn recovery_reads_durable_answer() {
    {
        let backend = Backend::Replay;
        let storage = Controlled::new(backend);
        let mut setup = Setup::new();
        preamble(&mut setup, "You are terse.");
        setup.faux.set_responses(vec![text_message("42").into()]);

        let (chat, root) = open_chat(storage.clone(), &setup);
        chat.resume().unwrap();
        let submission = root.submit(SubmissionDraft::input("answer?")).unwrap();
        let settled = submission.wait(&bg()).unwrap();
        assert_eq!(settled.status, SubmissionStatus::Done);

        let answer = root
            .commit(|tx| Ok(tx.entry_of("ultron.assistant", settled.answer.unwrap())?))
            .unwrap()
            .unwrap();
        assert_eq!(
            text_of(&first_message(&answer).unwrap()).as_deref(),
            Some("42")
        );
        chat.close().unwrap();

        let (chat, root) = open_chat(storage.reopen(), &setup);
        assert_eq!(
            chat.submission(submission.id)
                .unwrap()
                .unwrap()
                .status()
                .unwrap(),
            settled
        );
        assert_eq!(
            ultron_json::stringify_exact(&js(&root
                .commit(|tx| Ok(tx.entry_of("ultron.assistant", settled.answer.unwrap())?))
                .unwrap())),
            ultron_json::stringify_exact(&js(&Some(answer)))
        );
        chat.close().unwrap();
    }
}
