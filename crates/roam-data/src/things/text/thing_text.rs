//! ThingText owner logic, server edits (`replace`/`set_text`), quoting, and caller marks matching `thing-text.ts`.

use super::anchor::{AnchorPlace, TextAnchor, TextQuote, place_of};
use super::change_set::change_of;
use super::fold::{FoldWatch, fold_due, fold_step, fold_watch};
use super::log::{LogState, OwnerState, TextLog, TextOpened, apply_batch, joined, left, snapshot_of_owner, take};
use super::mutations::{Mutation, MutationApplied, TextState, apply_mutation, base36, delete_of};
use super::rope::{decode_well_formed_utf16, utf16_len_of};
use super::source::{DocumentTextSource, SqliteTextStore, TextStep, TextStoreError, fresh_lineage};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Selection as cursor ids `[anchor_bunch, anchor_counter, head_bunch, head_counter]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSelection(pub Option<String>, pub u64, pub Option<String>, pub u64);

/// Owner of a cursor event (a person by name, or an agent by session id).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum CursorOwner {
    Person { name: String },
    Agent { session: String },
}

/// Cursor broadcast event matching `TextCursor` in `thing-text.ts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextCursor {
    pub owner: CursorOwner,
    pub client: u64,
    pub selection: Option<TextSelection>,
    pub lineage: String,
}

/// Arguments for a client batch submission (`textEdit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEditArgs {
    pub lineage: String,
    pub client: u64,
    pub seq: u64,
    pub mutations: Vec<Mutation>,
}

/// Owner answer to a client batch submission (`textEdit`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TextEdited {
    Applied,
    Resync,
}

/// Exact single-occurrence server replacement (`replace`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextReplacement {
    pub old: String,
    pub new: String,
}

/// Result of a committed read or server edit (`read`, `replace`, `set_text`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextWritten {
    pub counter: u64,
    pub text: String,
}

/// Structured errors matching `thing-text.ts` refusals and storage errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextEngineError {
    InvalidArgs(String),
    Forbidden(String),
    TextNotFound(String),
    TextNotUnique(String),
    TextSplitsCharacter(String),
    TextTooLong { length: usize, max_length: usize },
    TextMoved { got: String, current: String },
    CheckRefused(String),
    Transient(String),
    Store(TextStoreError),
}

impl TextEngineError {
    pub fn is_permanent_refusal(&self) -> bool {
        matches!(
            self,
            Self::InvalidArgs(_)
                | Self::Forbidden(_)
                | Self::TextTooLong { .. }
                | Self::TextSplitsCharacter(_)
                | Self::CheckRefused(_)
        )
    }
}

impl fmt::Display for TextEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgs(msg) => write!(f, "invalid args: {msg}"),
            Self::Forbidden(msg) => write!(f, "forbidden: {msg}"),
            Self::TextNotFound(msg) => write!(f, "textNotFound: {msg}"),
            Self::TextNotUnique(msg) => write!(f, "textNotUnique: {msg}"),
            Self::TextSplitsCharacter(msg) => write!(f, "textSplitsCharacter: {msg}"),
            Self::TextTooLong { length, max_length } => {
                write!(f, "textTooLong: {length} code units exceeds max {max_length}")
            }
            Self::TextMoved { got, current } => {
                write!(f, "textMoved: anchor lineage {got} differs from current {current}")
            }
            Self::CheckRefused(msg) => write!(f, "check refused: {msg}"),
            Self::Transient(msg) => write!(f, "transient error: {msg}"),
            Self::Store(err) => write!(f, "store error: {err}"),
        }
    }
}

impl std::error::Error for TextEngineError {}

impl From<TextStoreError> for TextEngineError {
    fn from(err: TextStoreError) -> Self {
        Self::Store(err)
    }
}

/// Optional server-side content check invoked before committing server edits.
pub type TextCheckFn = Box<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Configuration for a [`ThingTextOwner`].
#[derive(Default)]
pub struct ThingTextOptions {
    pub seed: String,
    pub max_length: Option<usize>,
    pub check: Option<TextCheckFn>,
}

/// Computes the 128-bit SHA-256 base64url (no padding) caller mark matching `markOf` in `thing-text.ts`.
pub fn mark_of(caller_key: &str) -> String {
    let digest = Sha256::digest(caller_key.as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..16])
}

/// Where `mutations` wrote last as a selection of ids, matching `lastWritten` in `thing-text.ts`.
pub fn last_written(mutations: &[Mutation]) -> Option<TextSelection> {
    match mutations.last()? {
        Mutation::InsertNext {
            bunch, counter, text, ..
        } => Some(TextSelection(
            Some(bunch.clone()),
            *counter,
            Some(bunch.clone()),
            counter + utf16_len_of(text) as u64,
        )),
        Mutation::InsertNew {
            after_bunch,
            after_counter,
            bunch,
            counter,
            text,
            ..
        } => Some(TextSelection(
            after_bunch.clone(),
            *after_counter,
            Some(bunch.clone()),
            counter + (utf16_len_of(text) as u64).saturating_sub(1),
        )),
        Mutation::Delete {
            start_bunch,
            start_counter,
            ..
        } => Some(TextSelection(
            Some(start_bunch.clone()),
            *start_counter,
            Some(start_bunch.clone()),
            *start_counter,
        )),
    }
}

#[derive(Clone, Debug)]
struct OwnServerClient {
    client: u64,
    bunches: u64,
    seq: u64,
}

struct OpenCommit {
    state: OwnerState,
    client: u64,
    taken: u64,
}

impl OpenCommit {
    fn new(state: OwnerState, client: u64, taken: u64) -> Self {
        Self { state, client, taken }
    }
}

struct EditCommit {
    edited: TextEdited,
    due: bool,
}

impl EditCommit {
    fn resync(cur: &OwnerState) -> TextStep<Self> {
        TextStep {
            state: cur.clone(),
            row: None,
            result: Self {
                edited: TextEdited::Resync,
                due: false,
            },
        }
    }

    fn applied_noop(cur: &OwnerState) -> TextStep<Self> {
        TextStep {
            state: cur.clone(),
            row: None,
            result: Self {
                edited: TextEdited::Applied,
                due: false,
            },
        }
    }
}

struct ServerEditCommit {
    written: TextWritten,
    due: bool,
    lineage: String,
    selection: Option<TextSelection>,
}

/// Authoritative owner of a single `(thing, key)` collaborative text backed by [`SqliteTextStore`].
pub struct ThingTextOwner {
    source: DocumentTextSource,
    thing: String,
    key: String,
    max_length: Option<usize>,
    check: Option<TextCheckFn>,
    watch: Mutex<FoldWatch>,
    own_clients: Mutex<HashMap<String, OwnServerClient>>,
    cursors: Mutex<Vec<TextCursor>>,
    tracked: AtomicBool,
}

impl ThingTextOwner {
    pub fn new(
        store: SqliteTextStore,
        thing: impl Into<String>,
        key: impl Into<String>,
        options: ThingTextOptions,
    ) -> Self {
        let thing = thing.into();
        let key = key.into();
        let source = DocumentTextSource::new(store, &thing, &key, options.seed);
        Self {
            source,
            thing,
            key,
            max_length: options.max_length,
            check: options.check,
            watch: Mutex::new(fold_watch()),
            own_clients: Mutex::new(HashMap::new()),
            cursors: Mutex::new(Vec::new()),
            tracked: AtomicBool::new(false),
        }
    }

    pub fn store(&self) -> &SqliteTextStore {
        self.source.store()
    }

    pub fn log(&self) -> Result<TextLog, TextEngineError> {
        Ok(self.source.log()?)
    }

    pub fn drain_cursors(&self) -> Vec<TextCursor> {
        self.cursors.lock().map_or_default(|mut q| std::mem::take(&mut *q))
    }

    fn emit_cursor(&self, cursor: TextCursor) {
        if let Ok(mut q) = self.cursors.lock() {
            q.push(cursor);
        }
    }

    fn ensure_tracked(&self) -> Result<(), TextEngineError> {
        if self.key.is_empty() || self.tracked.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.source.store().track_key(&self.thing, &self.key)?;
        self.tracked.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn check_length(&self, after: &OwnerState, before: &OwnerState) -> Result<(), TextEngineError> {
        let Some(max_len) = self.max_length else {
            return Ok(());
        };
        let len = after.text.text.utf16_len();
        if len > max_len && len > before.text.text.utf16_len() {
            return Err(TextEngineError::TextTooLong {
                length: len,
                max_length: max_len,
            });
        }
        Ok(())
    }

    fn run_check(&self, text: &str) -> Result<(), TextEngineError> {
        if let Some(ref check) = self.check {
            check(text).map_err(TextEngineError::CheckRefused)?;
        }
        Ok(())
    }

    fn check_fold_due(&self, state: &OwnerState, mutations_len: usize) -> bool {
        let log_state = state.as_log_state();
        self.watch
            .lock()
            .is_ok_and(|mut w| fold_due(&log_state, mutations_len, &mut w))
    }

    fn open_step(cur: &OwnerState, mark: &str, client: Option<u64>) -> TextStep<OpenCommit> {
        if let Some(cid) = client
            && let Some(member) = cur.members.get(cid)
            && member.mark == mark
        {
            return TextStep {
                state: cur.clone(),
                row: None,
                result: OpenCommit::new(cur.clone(), cid, member.seq),
            };
        }
        let (step, new_client) = joined(cur, mark);
        let result = OpenCommit::new(step.state.clone(), new_client, 0);
        TextStep {
            state: step.state,
            row: Some(step.row),
            result,
        }
    }

    /// Opens or reopens the text for caller `mark`. Reopening an existing member keeps its client number and returns `taken`.
    pub fn open(&self, mark: &str, client: Option<u64>) -> Result<TextOpened, TextEngineError> {
        self.ensure_tracked()?;
        let opened = self
            .source
            .commit::<OpenCommit, TextEngineError>(|cur| Ok(Self::open_step(cur, mark, client)))?;
        Ok(TextOpened {
            snapshot: snapshot_of_owner(&opened.state),
            client: opened.client,
            taken: opened.taken,
        })
    }

    fn edit_step(
        &self,
        cur: &OwnerState,
        mark: &str,
        args: &TextEditArgs,
    ) -> Result<TextStep<EditCommit>, TextEngineError> {
        let Some(member) = cur.members.get(args.client) else {
            return Ok(EditCommit::resync(cur));
        };
        if member.mark != mark || args.lineage != cur.lineage {
            return Ok(EditCommit::resync(cur));
        }
        if args.seq <= member.seq {
            return Ok(EditCommit::applied_noop(cur));
        }
        let mut step = apply_batch(cur, args.client, args.seq, &args.mutations);
        self.check_length(&step.state, cur)?;
        let committed_counter = step.state.counter;
        take(&mut step.state, args.client, args.seq, committed_counter);
        let due = self.check_fold_due(&step.state, args.mutations.len());
        Ok(TextStep {
            state: step.state,
            row: Some(step.row),
            result: EditCommit {
                edited: TextEdited::Applied,
                due,
            },
        })
    }

    /// Commits a client batch (`textEdit`), validating bunch ownership, membership, lineage, idempotency, and bounds.
    pub fn edit(&self, mark: &str, args: &TextEditArgs) -> Result<TextEdited, TextEngineError> {
        let prefix = format!("{}.", base36(args.client));
        if !args.mutations.iter().all(|m| m.owns_ids(&prefix)) {
            return Err(TextEngineError::InvalidArgs(format!(
                "mutation makes ids outside client {}'s bunches",
                args.client
            )));
        }
        let committed = self.source.commit(|cur| self.edit_step(cur, mark, args))?;
        if committed.due {
            let _ = self.fold(&args.lineage)?;
        }
        Ok(committed.edited)
    }

    fn leave_member(&self, mark: &str, client: u64) -> Result<bool, TextEngineError> {
        self.source.commit::<bool, TextEngineError>(|cur| {
            if cur.members.get(client).is_none_or(|m| m.mark != mark) {
                return Ok(TextStep {
                    state: cur.clone(),
                    row: None,
                    result: false,
                });
            }
            let step = left(cur, client);
            Ok(TextStep {
                state: step.state,
                row: Some(step.row),
                result: true,
            })
        })
    }

    /// Updates cursor selection (`Some`) or records clean member leave (`None`).
    pub fn select(
        &self,
        mark: &str,
        by: Option<CursorOwner>,
        lineage: &str,
        client: u64,
        selection: Option<TextSelection>,
    ) -> Result<(), TextEngineError> {
        let emit = match selection {
            Some(_) => self
                .source
                .read(|cur| cur.members.get(client).is_some_and(|m| m.mark == mark) && cur.lineage == lineage)?,
            None => self.leave_member(mark, client)?,
        };
        if emit && let Some(owner) = by {
            self.emit_cursor(TextCursor {
                owner,
                client,
                selection,
                lineage: lineage.to_owned(),
            });
        }
        Ok(())
    }

    /// Folds the text into a fresh lineage if its current lineage still equals `expected_lineage`.
    pub fn fold(&self, expected_lineage: &str) -> Result<bool, TextEngineError> {
        let did_fold = self.source.commit::<bool, TextEngineError>(|cur| {
            if cur.lineage != expected_lineage {
                return Ok(TextStep {
                    state: cur.clone(),
                    row: None,
                    result: false,
                });
            }
            let step = fold_step(cur, fresh_lineage());
            Ok(TextStep {
                state: step.state,
                row: Some(step.row),
                result: true,
            })
        })?;
        if did_fold && let Ok(mut own) = self.own_clients.lock() {
            own.clear();
        }
        Ok(did_fold)
    }

    /// Unconditionally folds the current lineage into a fresh lineage and returns the new lineage id.
    pub fn force_fold(&self) -> Result<String, TextEngineError> {
        let new_lineage = fresh_lineage();
        self.source.commit::<(), TextEngineError>(|cur| {
            let step = fold_step(cur, new_lineage.clone());
            Ok(TextStep {
                state: step.state,
                row: Some(step.row),
                result: (),
            })
        })?;
        if let Ok(mut own) = self.own_clients.lock() {
            own.clear();
        }
        Ok(new_lineage)
    }

    /// Reads the current committed text and counter.
    pub fn read(&self) -> Result<TextWritten, TextEngineError> {
        Ok(self.source.read(|cur| TextWritten {
            counter: cur.counter,
            text: cur.text.text.as_string(),
        })?)
    }

    /// Gives an unstored text its initial content; returns `false` if already stored.
    pub fn start(&self, text: &str) -> Result<bool, TextEngineError> {
        self.ensure_tracked()?;
        if let Some(max_len) = self.max_length {
            let len = utf16_len_of(text);
            if len > max_len {
                return Err(TextEngineError::TextTooLong {
                    length: len,
                    max_length: max_len,
                });
            }
        }
        self.run_check(text)?;
        Ok(self.source.start(text)?)
    }

    /// Validates raw UTF-16 initial text, refusing lone surrogates before writing anything.
    pub fn start_utf16(&self, units: &[u16]) -> Result<bool, TextEngineError> {
        let text = decode_well_formed_utf16(units)
            .ok_or_else(|| TextEngineError::TextSplitsCharacter("first text contains lone surrogate".into()))?;
        self.start(&text)
    }

    /// Quotes `anchors` against the current committed text; refuses any anchor from an older lineage.
    pub fn quote(&self, anchors: &[TextAnchor]) -> Result<Vec<TextQuote>, TextEngineError> {
        self.source.commit::<Vec<TextQuote>, TextEngineError>(|cur| {
            let quoted = quote_in_state(&cur.as_log_state(), anchors)?;
            Ok(TextStep {
                state: cur.clone(),
                row: None,
                result: quoted,
            })
        })
    }

    fn ensure_own_client(&self, mark: &str) -> Result<u64, TextEngineError> {
        if let Ok(own) = self.own_clients.lock()
            && let Some(c) = own.get(mark)
        {
            return Ok(c.client);
        }
        let client = self.source.commit::<u64, TextEngineError>(|cur| {
            let (step, cid) = joined(cur, "");
            Ok(TextStep {
                state: step.state,
                row: Some(step.row),
                result: cid,
            })
        })?;
        if let Ok(mut own) = self.own_clients.lock() {
            own.entry(mark.to_owned()).or_insert(OwnServerClient {
                client,
                bunches: 0,
                seq: 1,
            });
        }
        Ok(client)
    }

    fn next_own_meta(&self, mark: &str) -> Result<OwnServerClient, TextEngineError> {
        let cid = self.ensure_own_client(mark)?;
        let mut own = self
            .own_clients
            .lock()
            .map_err(|_| TextEngineError::Store(TextStoreError::LockPoisoned))?;
        let entry = own.entry(mark.to_owned()).or_insert(OwnServerClient {
            client: cid,
            bunches: 0,
            seq: 1,
        });
        let snapshot = entry.clone();
        entry.seq += 1;
        Ok(snapshot)
    }

    fn update_own_bunches(&self, mark: &str, bunches: u64) {
        if let Ok(mut own) = self.own_clients.lock()
            && let Some(entry) = own.get_mut(mark)
        {
            entry.bunches = bunches;
        }
    }

    fn server_edit(
        &self,
        mark: &str,
        session: Option<&str>,
        make: impl FnOnce(&OwnerState, &mut dyn FnMut() -> String) -> Result<Vec<Mutation>, TextEngineError>,
    ) -> Result<TextWritten, TextEngineError> {
        self.ensure_tracked()?;
        let mut meta = self.next_own_meta(mark)?;
        let committed = self.source.commit::<ServerEditCommit, TextEngineError>(|cur| {
            let prefix = base36(meta.client);
            let mut next_bunch = || {
                let b = format!("{prefix}.{}", base36(meta.bunches));
                meta.bunches += 1;
                b
            };
            let mutations = make(cur, &mut next_bunch)?;
            let mut step = apply_batch(cur, meta.client, meta.seq, &mutations);
            self.check_length(&step.state, cur)?;
            let text = step.state.text.text.as_string();
            self.run_check(&text)?;
            let committed_counter = step.state.counter;
            take(&mut step.state, meta.client, meta.seq, committed_counter);
            let result = ServerEditCommit {
                written: TextWritten {
                    counter: step.state.counter,
                    text,
                },
                due: self.check_fold_due(&step.state, mutations.len()),
                lineage: step.state.lineage.clone(),
                selection: last_written(&mutations),
            };
            Ok(TextStep {
                state: step.state,
                row: Some(step.row),
                result,
            })
        })?;
        self.update_own_bunches(mark, meta.bunches);
        if let (Some(sel), Some(sess)) = (committed.selection, session) {
            self.emit_cursor(TextCursor {
                owner: CursorOwner::Agent {
                    session: sess.to_owned(),
                },
                client: meta.client,
                selection: Some(sel),
                lineage: committed.lineage.clone(),
            });
        }
        if committed.due {
            let _ = self.fold(&committed.lineage)?;
        }
        Ok(committed.written)
    }

    /// Applies exact single-occurrence `edits` as merged server mutations.
    pub fn replace(
        &self,
        edits: &[TextReplacement],
        mark: &str,
        session: Option<&str>,
    ) -> Result<TextWritten, TextEngineError> {
        self.server_edit(mark, session, |cur, bunch| replacements_as_mutations(cur, edits, bunch))
    }

    /// Validates raw UTF-16 replacement text (refusing lone surrogates) before applying `replace`.
    pub fn replace_utf16(
        &self,
        old: &str,
        new_units: &[u16],
        mark: &str,
        session: Option<&str>,
    ) -> Result<TextWritten, TextEngineError> {
        let new = decode_well_formed_utf16(new_units)
            .ok_or_else(|| TextEngineError::TextSplitsCharacter("replacement contains lone surrogate".into()))?;
        self.replace(
            &[TextReplacement {
                old: old.to_owned(),
                new,
            }],
            mark,
            session,
        )
    }

    /// Whole-text write (or three-way merge relative to `base`) applied as merged server mutations.
    pub fn set_text(
        &self,
        next: &str,
        base: Option<&str>,
        mark: &str,
        session: Option<&str>,
    ) -> Result<TextWritten, TextEngineError> {
        self.server_edit(mark, session, |cur, bunch| text_as_mutations(cur, next, base, bunch))
    }
}

fn quote_in_state(state: &LogState, anchors: &[TextAnchor]) -> Result<Vec<TextQuote>, TextEngineError> {
    let mut out = Vec::with_capacity(anchors.len());
    for anchor in anchors {
        if anchor.lineage != state.lineage {
            return Err(TextEngineError::TextMoved {
                got: anchor.lineage.clone(),
                current: state.lineage.clone(),
            });
        }
        match place_of(&state.text.ids, anchor) {
            AnchorPlace::Unknown => {
                return Err(TextEngineError::InvalidArgs(
                    "anchor names ids the text does not have".into(),
                ));
            }
            AnchorPlace::Deleted => out.push(TextQuote::Deleted),
            AnchorPlace::Range { from, to } => {
                if state.text.text.splits_pair(from) || state.text.text.splits_pair(to) {
                    return Err(TextEngineError::TextSplitsCharacter(
                        "anchor stretch would split a character".into(),
                    ));
                }
                let quoted = state
                    .text
                    .text
                    .slice_utf16(from, to)
                    .ok_or_else(|| TextEngineError::TextSplitsCharacter("anchor stretch failed to slice".into()))?;
                out.push(TextQuote::Text { from, to, text: quoted });
            }
        }
    }
    Ok(out)
}

fn replacements_as_mutations(
    current: &OwnerState,
    edits: &[TextReplacement],
    bunch: &mut dyn FnMut() -> String,
) -> Result<Vec<Mutation>, TextEngineError> {
    let mut made = Vec::new();
    let mut state = current.text.clone();
    for edit in edits {
        if edit.old.is_empty() {
            return Err(TextEngineError::InvalidArgs(
                "replacement old text must be non-empty".into(),
            ));
        }
        let text = state.text.as_string();
        let Some(byte_at) = text.find(&edit.old) else {
            return Err(TextEngineError::TextNotFound(edit.old.clone()));
        };
        if text[byte_at + 1..].contains(&edit.old) {
            return Err(TextEngineError::TextNotUnique(edit.old.clone()));
        }
        let at_u16 = utf16_len_of(&text[..byte_at]);
        let old_u16 = utf16_len_of(&edit.old);
        if state.text.splits_pair(at_u16) || state.text.splits_pair(at_u16 + old_u16) {
            return Err(TextEngineError::TextSplitsCharacter(edit.old.clone()));
        }
        let step_muts = stretch_as_mutations(&state, at_u16, at_u16 + old_u16, &edit.new, bunch)?;
        state = apply_all_required(&state, &step_muts, &mut made)?;
    }
    Ok(made)
}

fn text_as_mutations(
    current: &OwnerState,
    next: &str,
    base: Option<&str>,
    bunch: &mut dyn FnMut() -> String,
) -> Result<Vec<Mutation>, TextEngineError> {
    let text = current.text.text.as_string();
    let wanted = change_of(base.unwrap_or(&text), next);
    let changes = match base {
        None => wanted,
        Some(b) => wanted
            .map(&change_of(b, &text), false)
            .ok_or_else(|| TextEngineError::InvalidArgs("failed to map three-way base change".into()))?,
    };
    let mut stretches = Vec::new();
    changes.iter_changes(|from, to, _fb, _tb, inserted| {
        stretches.push((from, to, inserted.to_owned()));
    });
    let mut made = Vec::new();
    let mut state = current.text.clone();
    for (from, to, insert) in stretches.into_iter().rev() {
        let step_muts = stretch_as_mutations(&state, from, to, &insert, bunch)?;
        state = apply_all_required(&state, &step_muts, &mut made)?;
    }
    Ok(made)
}

fn apply_all_required(
    state: &TextState,
    mutations: &[Mutation],
    made: &mut Vec<Mutation>,
) -> Result<TextState, TextEngineError> {
    let mut after = state.clone();
    for m in mutations {
        match apply_mutation(&after, m) {
            MutationApplied::Applied { state: next, .. } => {
                after = next;
                made.push(m.clone());
            }
            MutationApplied::Dropped => {
                return Err(TextEngineError::InvalidArgs(
                    "server edit mutation did not apply".into(),
                ));
            }
        }
    }
    Ok(after)
}

fn stretch_as_mutations(
    state: &TextState,
    from: usize,
    to: usize,
    insert: &str,
    bunch: &mut dyn FnMut() -> String,
) -> Result<Vec<Mutation>, TextEngineError> {
    let mut made = Vec::new();
    if to > from {
        let del = delete_of(&state.ids, from, to)
            .ok_or_else(|| TextEngineError::InvalidArgs("invalid delete range".into()))?;
        made.push(del);
    }
    if !insert.is_empty() {
        let after = if from == 0 { None } else { state.ids.at(from - 1) };
        made.push(Mutation::InsertNew {
            in_word: false,
            after_bunch: after.as_ref().map(|a| a.bunch_id.clone()),
            after_counter: after.map_or(0, |a| a.counter),
            bunch: bunch(),
            counter: 0,
            text: insert.to_owned(),
        });
    }
    Ok(made)
}
