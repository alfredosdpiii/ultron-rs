//! Editor-facing `TextSession` driving `TextClient` over a `TextPort` matching `text-session.ts`.

use super::anchor::{AnchorRange, TextAnchor};
use super::change_set::ChangeSet;
use super::client::{CursorIds, Received, Resynced, TextClient};
use super::log::{TextLog, TextOpened};
use super::rope::RopeText;
use super::thing_text::{
    CursorOwner, TextCursor, TextEditArgs, TextEdited, TextEngineError, TextSelection, ThingTextOwner,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Duration an agent cursor remains visible after its edit (4 s).
pub const AGENT_CURSOR_MS: u64 = 4_000;

/// Duration after which an unheard person cursor is dropped (60 s).
pub const CURSOR_GONE_MS: u64 = 60_000;

/// Refresh interval for open sessions to re-advertise their cursor (20 s).
pub const CURSOR_AGAIN_MS: u64 = 20_000;

/// Maximum drain wait when closing a session (10 s).
pub const CLOSE_DRAIN_MS: u64 = 10_000;

/// Transport abstraction connecting a [`TextSession`] to an owner (direct, loopback, or fault-injected).
pub trait TextPort {
    fn open(&self, client: Option<u64>) -> Result<TextOpened, TextEngineError>;
    fn log(&self) -> Result<TextLog, TextEngineError>;
    fn edit(&self, args: &TextEditArgs) -> Result<TextEdited, TextEngineError>;
    fn select(&self, lineage: &str, client: u64, selection: Option<TextSelection>) -> Result<(), TextEngineError>;
}

/// Direct in-process [`TextPort`] bound to a [`ThingTextOwner`] and caller identity.
pub struct OwnerTextPort {
    owner: Arc<ThingTextOwner>,
    mark: String,
    cursor_owner: Option<CursorOwner>,
    writable: bool,
}

impl OwnerTextPort {
    pub fn new(
        owner: Arc<ThingTextOwner>,
        mark: impl Into<String>,
        cursor_owner: Option<CursorOwner>,
        writable: bool,
    ) -> Self {
        Self {
            owner,
            mark: mark.into(),
            cursor_owner,
            writable,
        }
    }
}

impl TextPort for OwnerTextPort {
    fn open(&self, client: Option<u64>) -> Result<TextOpened, TextEngineError> {
        self.owner.open(&self.mark, client)
    }

    fn log(&self) -> Result<TextLog, TextEngineError> {
        self.owner.log()
    }

    fn edit(&self, args: &TextEditArgs) -> Result<TextEdited, TextEngineError> {
        if !self.writable {
            return Err(TextEngineError::Forbidden("reader cannot edit text".into()));
        }
        self.owner.edit(&self.mark, args)
    }

    fn select(&self, lineage: &str, client: u64, selection: Option<TextSelection>) -> Result<(), TextEngineError> {
        self.owner
            .select(&self.mark, self.cursor_owner.clone(), lineage, client, selection)
    }
}

/// Someone else's cursor resolved to UTF-16 offsets in the shown text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownCursor {
    pub owner: CursorOwner,
    pub client: u64,
    pub anchor: usize,
    pub head: usize,
}

#[derive(Clone, Debug)]
struct OtherCursor {
    owner: CursorOwner,
    selection: TextSelection,
    lineage: String,
    heard_ms: u64,
}

impl OtherCursor {
    fn expiry_ms(&self) -> u64 {
        let ttl = match self.owner {
            CursorOwner::Agent { .. } => AGENT_CURSOR_MS,
            CursorOwner::Person { .. } => CURSOR_GONE_MS,
        };
        self.heard_ms.saturating_add(ttl)
    }

    fn is_live(&self, now_ms: u64) -> bool {
        now_ms < self.expiry_ms()
    }

    fn resolve(&self, client: u64, text_client: &TextClient) -> Option<ShownCursor> {
        if self.lineage != text_client.lineage() {
            return None;
        }
        let anchor = text_client.position_of(&CursorIds(self.selection.0.clone(), self.selection.1))?;
        let head = text_client.position_of(&CursorIds(self.selection.2.clone(), self.selection.3))?;
        Some(ShownCursor {
            owner: self.owner.clone(),
            client,
            anchor,
            head,
        })
    }
}

/// Editor-facing collaborative text session wrapping [`TextClient`] and [`TextPort`].
pub struct TextSession<P: TextPort> {
    port: P,
    client: TextClient,
    needs_resync: bool,
    closed: bool,
    selection: Option<TextSelection>,
    sent_selection: Option<TextSelection>,
    others: HashMap<u64, OtherCursor>,
}

impl<P: TextPort> TextSession<P> {
    pub fn open(port: P) -> Result<Self, TextEngineError> {
        let opened = port.open(None)?;
        let client = TextClient::new(&opened).map_err(|e| TextEngineError::Store(e.into()))?;
        Ok(Self {
            port,
            client,
            needs_resync: false,
            closed: false,
            selection: None,
            sent_selection: None,
            others: HashMap::new(),
        })
    }

    pub fn port(&self) -> &P {
        &self.port
    }

    pub fn text(&self) -> &RopeText {
        self.client.text()
    }

    pub fn pending(&self) -> bool {
        self.client.pending()
    }

    pub fn client_id(&self) -> u64 {
        self.client.client()
    }

    pub fn lineage(&self) -> &str {
        self.client.lineage()
    }

    pub fn counter(&self) -> u64 {
        self.client.counter()
    }

    pub fn inner(&self) -> &TextClient {
        &self.client
    }

    pub fn inner_mut(&mut self) -> &mut TextClient {
        &mut self.client
    }

    pub fn edit(&mut self, changes: &ChangeSet) -> Option<ChangeSet> {
        self.client.edit(changes)
    }

    pub fn anchor(&self, from: usize, to: usize) -> Option<TextAnchor> {
        self.client.anchor(from, to)
    }

    pub fn range_of(&self, anchor: &TextAnchor) -> AnchorRange {
        self.client.range_of(anchor)
    }

    pub fn committed_range_of(&self, anchor: &TextAnchor) -> AnchorRange {
        self.client.committed_range_of(anchor)
    }

    /// Updates local cursor selection (as UTF-16 offsets) and prepares it for broadcast.
    pub fn select(&mut self, anchor: usize, head: usize) {
        let a = self.client.cursor_at(anchor);
        let h = self.client.cursor_at(head);
        self.selection = Some(TextSelection(a.0, a.1, h.0, h.1));
    }

    /// Sends the current selection if it changed since the last send.
    pub fn send_selection(&mut self) -> Result<(), TextEngineError> {
        if self.closed {
            return Ok(());
        }
        let Some(ref sel) = self.selection else {
            return Ok(());
        };
        if self.sent_selection.as_ref() == Some(sel) {
            return Ok(());
        }
        self.port
            .select(self.client.lineage(), self.client.client(), Some(sel.clone()))?;
        self.sent_selection = Some(sel.clone());
        Ok(())
    }

    /// Records a remote cursor event at `now_ms`.
    pub fn heard_cursor(&mut self, cursor: TextCursor, now_ms: u64) {
        if self.closed || cursor.client == self.client.client() {
            return;
        }
        match cursor.selection {
            None => {
                self.others.remove(&cursor.client);
            }
            Some(selection) => {
                self.others.insert(
                    cursor.client,
                    OtherCursor {
                        owner: cursor.owner,
                        selection,
                        lineage: cursor.lineage,
                        heard_ms: now_ms,
                    },
                );
            }
        }
    }

    /// Returns visible remote cursors at `now_ms`, pruning expired ones and filtering by current lineage.
    pub fn cursors_at(&mut self, now_ms: u64) -> Vec<ShownCursor> {
        self.others.retain(|_, other| other.is_live(now_ms));
        self.others
            .iter()
            .filter_map(|(&client, other)| other.resolve(client, &self.client))
            .collect()
    }

    fn selection_offsets(&self) -> Option<(usize, usize)> {
        let sel = self.selection.as_ref()?;
        let anchor = self.client.position_of(&CursorIds(sel.0.clone(), sel.1))?;
        let head = self.client.position_of(&CursorIds(sel.2.clone(), sel.3))?;
        Some((anchor, head))
    }

    fn refold_selection(&mut self, before: Option<(usize, usize)>, changes: Option<&ChangeSet>) {
        self.sent_selection = None;
        if let Some((a, h)) = before {
            let new_a = changes.map_or(a, |c| c.map_pos(a, -1));
            let new_h = changes.map_or(h, |c| c.map_pos(h, -1));
            self.select(new_a, new_h);
        }
    }

    /// Consumes a log window from the owner, triggering a snapshot resync if behind the window.
    pub fn receive_log(&mut self, log: &TextLog) -> Result<Option<ChangeSet>, TextEngineError> {
        let prev_lineage = self.client.lineage().to_owned();
        let sel_before = (log.lineage != prev_lineage)
            .then(|| self.selection_offsets())
            .flatten();
        match self.client.receive(log) {
            Received::Resync => {
                self.needs_resync = true;
                Ok(self.resync_now()?.changes)
            }
            Received::Changes { changes, .. } => {
                if self.client.lineage() != prev_lineage {
                    self.refold_selection(sel_before, changes.as_ref());
                }
                Ok(changes)
            }
        }
    }

    /// Pulls the latest log from the port and applies it.
    pub fn sync_log(&mut self) -> Result<Option<ChangeSet>, TextEngineError> {
        let log = self.port.log()?;
        self.receive_log(&log)
    }

    fn handle_resync_reply(
        &mut self,
        batch_lineage: &str,
        batch_seq: u64,
    ) -> Result<Option<ChangeSet>, TextEngineError> {
        let mut changes = None;
        if batch_lineage == self.client.lineage() {
            if let Ok(log) = self.port.log() {
                changes = self.receive_log(&log)?;
            }
            self.client.declined(batch_seq);
            if self.client.lineage() == batch_lineage {
                self.needs_resync = true;
            }
        }
        if self.needs_resync {
            let res = self.resync_now()?;
            return Ok(res.changes.or(changes));
        }
        Ok(changes)
    }

    fn handle_edit_err(&mut self, batch_seq: u64, err: TextEngineError) -> TextEngineError {
        if err.is_permanent_refusal() {
            let _ = self.client.refused(batch_seq);
        } else {
            self.client.failed(batch_seq);
        }
        err
    }

    /// Sends one pending batch to the owner, handling `Applied`, `Resync`, permanent refusal, and transient failure.
    pub fn send_one(&mut self) -> Result<Option<ChangeSet>, TextEngineError> {
        if self.needs_resync {
            return Ok(self.resync_now()?.changes);
        }
        let Some(batch) = self.client.send() else {
            return Ok(None);
        };
        let args = TextEditArgs {
            lineage: batch.lineage.clone(),
            client: batch.client,
            seq: batch.seq,
            mutations: batch.mutations,
        };
        match self.port.edit(&args) {
            Ok(TextEdited::Applied) => {
                self.client.answered(batch.seq);
                Ok(None)
            }
            Ok(TextEdited::Resync) => self.handle_resync_reply(&batch.lineage, batch.seq),
            Err(err) => Err(self.handle_edit_err(batch.seq, err)),
        }
    }

    /// Reopens a snapshot from the owner, remapping pending edits and pulling the current log.
    pub fn resync_now(&mut self) -> Result<Resynced, TextEngineError> {
        let opened = self.port.open(Some(self.client.client()))?;
        self.needs_resync = false;
        let prev_lineage = self.client.lineage().to_owned();
        let sel_before = (opened.snapshot.lineage != prev_lineage)
            .then(|| self.selection_offsets())
            .flatten();
        let resynced = self
            .client
            .resync(&opened)
            .map_err(|e| TextEngineError::Store(e.into()))?;
        self.sent_selection = None;
        if self.client.lineage() != prev_lineage {
            self.refold_selection(sel_before, resynced.changes.as_ref());
        }
        if let Ok(log) = self.port.log() {
            let _ = self.client.receive(&log);
        }
        Ok(resynced)
    }

    /// Flushes all pending edits to the owner and pulls the confirming log rows until nothing is pending.
    pub fn flush(&mut self) -> Result<(), TextEngineError> {
        let mut guard = 0usize;
        while self.client.pending() && guard < 10_000 {
            guard += 1;
            let _ = self.send_one()?;
            let _ = self.sync_log()?;
        }
        Ok(())
    }

    /// Drains pending edits and cleanly leaves the text so membership and remote cursor are cleared.
    pub fn close(&mut self) -> Result<(), TextEngineError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let drained = self.flush().is_ok() && !self.client.pending();
        if drained {
            let _ = self.port.select(self.client.lineage(), self.client.client(), None);
        }
        Ok(())
    }
}
