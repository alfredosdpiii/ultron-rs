//! Admission, waits and withdrawal of durable submissions (spec §6). Port of upstream `harness/submissions.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use durable::{
    CommitChange, ConversationId, Session, SessionError, StorageWrite, SubmissionCreate,
    SubmissionId, SubmissionRecord, SubmissionSettlement, SubmissionStatus, SubmissionType, Tx,
    TxScope,
};
use ultron_json::JsonValue as Value;

use super::generation::start_run;
use super::inbox::{
    At, QueueModes, apply_boundary, entry_draft, is_stale, items, prepare_boundary,
    remove_inbox_item,
};
use super::live::live;
use super::util::{d, strict};
use crate::scheduler::cancel::{Ctx, Waiters};
use crate::scheduler::{HarnessError, Result};

/// What a busy conversation does with an input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WhenBusy {
    /// Queue it for the final boundary (the default).
    #[default]
    FollowUp,
    /// Queue it for the next boundary, `postTools` included.
    Steer,
    /// Write nothing and fail with `ConversationBusy`.
    Reject,
}

/// A submission before admission: user input (a string or content blocks) or a passive entry write.
#[derive(Clone, Debug, PartialEq)]
pub enum SubmissionDraft {
    Input {
        content: Value,
        when_busy: WhenBusy,
        request_id: Option<String>,
    },
    /// `entry` is an `EntryDraft` as JSON: `{ kind, model?, data?, head?: id | "self", edits? }`.
    Write {
        entry: Value,
        request_id: Option<String>,
    },
}

impl SubmissionDraft {
    pub fn input(content: impl Into<Value>) -> SubmissionDraft {
        SubmissionDraft::Input {
            content: content.into(),
            when_busy: WhenBusy::FollowUp,
            request_id: None,
        }
    }

    pub fn write(entry: Value) -> SubmissionDraft {
        SubmissionDraft::Write {
            entry,
            request_id: None,
        }
    }

    pub fn when_busy(self, mode: WhenBusy) -> SubmissionDraft {
        match self {
            SubmissionDraft::Input {
                content,
                request_id,
                ..
            } => SubmissionDraft::Input {
                content,
                when_busy: mode,
                request_id,
            },
            other => other,
        }
    }

    pub fn request_id(self, id: &str) -> SubmissionDraft {
        match self {
            SubmissionDraft::Input {
                content, when_busy, ..
            } => SubmissionDraft::Input {
                content,
                when_busy,
                request_id: Some(id.to_owned()),
            },
            SubmissionDraft::Write { entry, .. } => SubmissionDraft::Write {
                entry,
                request_id: Some(id.to_owned()),
            },
        }
    }

    fn kind(&self) -> SubmissionType {
        match self {
            SubmissionDraft::Input { .. } => SubmissionType::Input,
            SubmissionDraft::Write { .. } => SubmissionType::Write,
        }
    }

    fn request(&self) -> Option<&str> {
        match self {
            SubmissionDraft::Input { request_id, .. }
            | SubmissionDraft::Write { request_id, .. } => request_id.as_deref(),
        }
    }
}

fn type_name(kind: SubmissionType) -> &'static str {
    match kind {
        SubmissionType::Input => "input",
        SubmissionType::Write => "write",
    }
}

fn raw(
    conversation_id: ConversationId,
    request_id: Option<&str>,
    kind: SubmissionType,
    status: SubmissionStatus,
) -> SubmissionCreate {
    SubmissionCreate {
        conversation_id,
        request_id: request_id.map(str::to_owned),
        kind,
        status,
        entry: None,
        answer: None,
        reason: None,
        detail: None,
    }
}

fn lookup_existing_submission(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    draft: &SubmissionDraft,
) -> Result<Option<SubmissionId>> {
    let Some(request_id) = draft.request() else {
        return Ok(None);
    };
    let Some(existing) = tx.submission_by_request(conversation_id, request_id)? else {
        return Ok(None);
    };
    if existing.kind != draft.kind() {
        return Err(HarnessError::Error(format!(
            "Request {request_id} already identifies a submission of type {}",
            type_name(existing.kind)
        )));
    }
    Ok(Some(existing.id))
}

fn inbox_item_for_draft(id: SubmissionId, draft: &SubmissionDraft) -> Value {
    match draft {
        SubmissionDraft::Write { entry, .. } => {
            json!({ "id": id.0, "mode": "write", "entry": strict(entry.clone()) })
        }
        SubmissionDraft::Input {
            content, when_busy, ..
        } => {
            let mode = if *when_busy == WhenBusy::Steer {
                "steer"
            } else {
                "followUp"
            };
            json!({ "id": id.0, "mode": mode, "content": strict(content.clone()) })
        }
    }
}

fn queue_submission(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    draft: &SubmissionDraft,
    live: &chord_delta::Draft,
    mut boundary: Option<super::inbox::Boundary>,
    now: u64,
) -> Result<SubmissionId> {
    let record = tx.create_submission(raw(
        conversation_id,
        draft.request(),
        draft.kind(),
        SubmissionStatus::Queued,
    ))?;
    let item = inbox_item_for_draft(record.id, draft);
    let inbox = match &boundary {
        Some(boundary) => boundary.inbox.clone(),
        None => tx.doc(&super::docs::INBOX, super::util::owner(conversation_id))?,
    };
    d(inbox.push(&[chord_delta::Seg::from("items")], vec![item]))?;
    let Some(boundary) = boundary.as_mut() else {
        return Ok(record.id);
    };
    let result = apply_boundary(tx, boundary, At::Final, now)?;
    if !result.users.is_empty() {
        start_run(tx, conversation_id, live, result.users)?;
    }
    Ok(record.id)
}

fn admit_idle_write(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    boundary: &super::inbox::Boundary,
    entry: &Value,
    request_id: Option<&str>,
) -> Result<SubmissionId> {
    let entry = entry_draft(&strict(entry.clone()))?;
    if is_stale(boundary, &entry) {
        let mut stale = raw(
            conversation_id,
            request_id,
            SubmissionType::Write,
            SubmissionStatus::Unanswered,
        );
        stale.reason = Some("stale".into());
        return Ok(tx.create_submission(stale)?.id);
    }
    let appended = tx.append_entry(conversation_id, entry)?;
    let mut done = raw(
        conversation_id,
        request_id,
        SubmissionType::Write,
        SubmissionStatus::Done,
    );
    done.entry = Some(appended.id);
    Ok(tx.create_submission(done)?.id)
}

fn place_input_submission(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    content: &Value,
    request_id: Option<&str>,
    now: u64,
) -> Result<SubmissionId> {
    let entry = tx.append_entry(
        conversation_id,
        super::inbox::user_entry(&strict(content.clone()), now),
    )?;
    let mut placed = raw(
        conversation_id,
        request_id,
        SubmissionType::Input,
        SubmissionStatus::Placed,
    );
    placed.entry = Some(entry.id);
    Ok(tx.create_submission(placed)?.id)
}

fn is_reject_when_busy(draft: &SubmissionDraft) -> bool {
    matches!(
        draft,
        SubmissionDraft::Input {
            when_busy: WhenBusy::Reject,
            ..
        }
    )
}

fn admit_idle_submission(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    boundary: &super::inbox::Boundary,
    live: &chord_delta::Draft,
    draft: &SubmissionDraft,
    now: u64,
) -> Result<SubmissionId> {
    match draft {
        SubmissionDraft::Write { entry, request_id } => {
            admit_idle_write(tx, conversation_id, boundary, entry, request_id.as_deref())
        }
        SubmissionDraft::Input {
            content,
            request_id,
            ..
        } => {
            let id =
                place_input_submission(tx, conversation_id, content, request_id.as_deref(), now)?;
            start_run(tx, conversation_id, live, vec![id])?;
            Ok(id)
        }
    }
}

fn prepare_admission_boundary(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    busy: bool,
    modes: QueueModes,
) -> Result<(Option<super::inbox::Boundary>, bool)> {
    if busy {
        return Ok((None, true));
    }
    let boundary = prepare_boundary(tx, conversation_id, modes)?;
    let waiting = !items(&boundary.inbox)?.is_empty();
    Ok((Some(boundary), waiting))
}

/// Admit a submission inside a commit (spec §6). A known request ID returns its existing submission without writing.
/// A busy conversation queues it in `ultron.inbox`, or rejects `WhenBusy::Reject` input with `ConversationBusy`. An idle
/// conversation with queued items queues it behind them and runs a final boundary. Otherwise idle input places a user
/// entry and starts a run, and an idle write appends its entry and settles `done`, or `stale` when its head reaches
/// before the active range.
pub fn admit_submission(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    draft: &SubmissionDraft,
    now: u64,
    modes: QueueModes,
) -> Result<SubmissionId> {
    if let Some(existing_id) = lookup_existing_submission(tx, conversation_id, draft)? {
        return Ok(existing_id);
    }
    let live = live(tx, conversation_id)?;
    let busy = super::util::get(&live, &["run"])?.is_some();
    if busy && is_reject_when_busy(draft) {
        return Err(HarnessError::Session(SessionError::Busy(conversation_id)));
    }
    let (boundary, waiting) = prepare_admission_boundary(tx, conversation_id, busy, modes)?;
    if waiting {
        return queue_submission(tx, conversation_id, draft, &live, boundary, now);
    }
    admit_idle_submission(
        tx,
        conversation_id,
        &boundary.expect("idle"),
        &live,
        draft,
        now,
    )
}

fn can_admit_with_steering(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    drafts: &[&SubmissionDraft],
    live: &chord_delta::Draft,
    modes: QueueModes,
) -> Result<bool> {
    if drafts
        .iter()
        .any(|draft| !matches!(draft, SubmissionDraft::Input { .. }))
    {
        return Ok(false);
    }
    for draft in drafts {
        if let Some(request_id) = draft.request()
            && tx
                .submission_by_request(conversation_id, request_id)?
                .is_some()
        {
            return Ok(false);
        }
    }
    if super::util::get(live, &["run"])?.is_some() {
        return Ok(false);
    }
    let boundary = prepare_boundary(tx, conversation_id, modes)?;
    Ok(items(&boundary.inbox)?.is_empty())
}

/// Admit input that starts a run together with the steering it takes before its first request, in one commit: the
/// TypeScript agent loop polls its steering queue once before the first request (`runLoop`), so a steer queued when
/// the run starts reaches the run's first request, after its prompt. On an idle conversation with an empty inbox, and
/// when no draft names a known request, `first`'s user entry and then each steer's are placed (all `placed`) and one
/// run starts for them; the IDs are returned in order. Otherwise nothing is written and `None` says to admit them one
/// by one.
pub(crate) fn admit_run_with_steering(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    first: &SubmissionDraft,
    steering: &[SubmissionDraft],
    now: u64,
    modes: QueueModes,
) -> Result<Option<Vec<SubmissionId>>> {
    let drafts: Vec<&SubmissionDraft> = std::iter::once(first).chain(steering).collect();
    let live = live(tx, conversation_id)?;
    if !can_admit_with_steering(tx, conversation_id, &drafts, &live, modes)? {
        return Ok(None);
    }
    let mut ids = Vec::new();
    for draft in drafts {
        let SubmissionDraft::Input {
            content,
            request_id,
            ..
        } = draft
        else {
            unreachable!("checked above")
        };
        ids.push(place_input_submission(
            tx,
            conversation_id,
            content,
            request_id.as_deref(),
            now,
        )?);
    }
    start_run(tx, conversation_id, &live, ids.clone())?;
    Ok(Some(ids))
}

/// Place input on a conversation created in this transaction (idle, with an empty inbox, so no table read is needed):
/// a user entry, a `placed` input submission, and a run for it.
pub(crate) fn place_initial_input(
    tx: &mut Tx<'_>,
    conversation_id: ConversationId,
    content: &Value,
    now: u64,
) -> Result<SubmissionId> {
    let live = live(tx, conversation_id)?;
    let entry = tx.append_entry(
        conversation_id,
        super::inbox::user_entry(&strict(content.clone()), now),
    )?;
    let mut placed = raw(
        conversation_id,
        None,
        SubmissionType::Input,
        SubmissionStatus::Placed,
    );
    placed.entry = Some(entry.id);
    let id = tx.create_submission(placed)?.id;
    start_run(tx, conversation_id, &live, vec![id])?;
    Ok(id)
}

/// What `abort` of a submission did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmissionAbort {
    Aborted,
    AlreadyPlaced,
    Settled,
    NotFound,
}

fn is_settled(record: &SubmissionRecord) -> bool {
    matches!(
        record.status,
        SubmissionStatus::Done | SubmissionStatus::Unanswered
    )
}

/// Waits and withdrawal of the submissions of one Harness.
pub(crate) struct Submissions {
    session: Session,
    waiters: Waiters<SubmissionId, SubmissionRecord>,
    closed: AtomicBool,
}

impl Submissions {
    pub(crate) fn new(session: Session) -> Result<Arc<Submissions>> {
        let submissions = Arc::new(Submissions {
            session: session.clone(),
            waiters: Waiters::new(),
            closed: AtomicBool::new(false),
        });
        let weak = Arc::downgrade(&submissions);
        session.subscribe_commits(move |publication| {
            let Some(submissions) = weak.upgrade() else {
                return;
            };
            resolve_settled_submissions(&submissions, &publication.changes);
        })?;
        let weak = Arc::downgrade(&submissions);
        session.subscribe_close(move || {
            if let Some(submissions) = weak.upgrade() {
                submissions.closed.store(true, Ordering::SeqCst);
                submissions
                    .waiters
                    .reject_all(crate::scheduler::closed_error(&submissions.session));
            }
        })?;
        Ok(submissions)
    }

    fn commit<T>(&self, change: impl FnOnce(&mut Tx<'_>) -> Result<T>) -> Result<T> {
        crate::scheduler::commit_on(&self.session, TxScope::default(), change)
    }

    pub(crate) fn status(&self, id: SubmissionId) -> Result<SubmissionRecord> {
        self.commit(|tx| tx.submission(id)?.ok_or_else(|| not_found(id)))
    }

    pub(crate) fn exists(&self, id: SubmissionId) -> Result<bool> {
        self.commit(|tx| Ok(tx.submission(id)?.is_some()))
    }

    /// Wait until the submission is `done` or `unanswered`; cancelling `ctx` cancels only the wait.
    pub(crate) fn wait(&self, id: SubmissionId, ctx: &Ctx) -> Result<SubmissionRecord> {
        let slot = self.commit(|tx| {
            let record = tx.submission(id)?.ok_or_else(|| not_found(id))?;
            if is_settled(&record) {
                return Ok(Err(record));
            }
            if self.closed.load(Ordering::SeqCst) {
                return Err(crate::scheduler::closed_error(&self.session));
            }
            Ok(Ok(self.waiters.add(id, ctx)?))
        })?;
        match slot {
            Err(record) => Ok(record),
            Ok(slot) => slot.wait(ctx),
        }
    }

    /// Withdraw a queued submission and remove its inbox item; placed inputs and settled submissions are reported.
    pub(crate) fn abort(
        &self,
        id: SubmissionId,
        conversation_id: Option<ConversationId>,
    ) -> Result<SubmissionAbort> {
        self.commit(|tx| abort_in_tx(tx, id, conversation_id))
    }
}

fn resolve_settled_submissions(submissions: &Submissions, changes: &[CommitChange]) {
    for change in changes {
        let CommitChange::Table(StorageWrite::Submission { value }) = change else {
            continue;
        };
        if is_settled(value) {
            submissions.waiters.resolve(&value.id, value.clone());
        }
    }
}

fn abort_in_tx(
    tx: &mut Tx<'_>,
    id: SubmissionId,
    conversation_id: Option<ConversationId>,
) -> Result<SubmissionAbort> {
    let Some(record) = tx.submission(id)? else {
        return Ok(SubmissionAbort::NotFound);
    };
    if conversation_id.is_some_and(|conversation| conversation != record.conversation_id) {
        return Ok(SubmissionAbort::NotFound);
    }
    match record.status {
        SubmissionStatus::Queued => {
            tx.settle_submission(
                id,
                SubmissionSettlement::Unanswered {
                    reason: "aborted".into(),
                    detail: None,
                },
            );
            remove_inbox_item(tx, record.conversation_id, id)?;
            Ok(SubmissionAbort::Aborted)
        }
        SubmissionStatus::Placed => Ok(SubmissionAbort::AlreadyPlaced),
        _ => Ok(SubmissionAbort::Settled),
    }
}

fn not_found(id: SubmissionId) -> HarnessError {
    HarnessError::Error(format!("Submission {} does not exist", id.0))
}
