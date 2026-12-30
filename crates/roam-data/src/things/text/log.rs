//! Append-only monotonic `TextLog` tuple rows (`Edit=0`, `Join=1`, `Fold=2`, `Leave=3`) matching `text-log.ts`.

use super::fold::folded_text_state;
use super::id_list::{CompactSavedIdList, IdList, IdListError};
use super::mutations::{Mutation, TextChange, TextState, apply_mutation_mut};
use super::rope::RopeText;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Maximum members persisted in a text snapshot before evicting the least-recently-heard member.
pub const KEEP_MEMBERS: usize = 1024;

/// One row of a text's append-only log, serialized as a tag-first JSON tuple.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireTextRow", into = "WireTextRow")]
pub enum TextRow {
    /// Tag 0: `[0, counter, client, seq, mutations]`
    Edit {
        counter: u64,
        client: u64,
        seq: u64,
        mutations: Vec<Mutation>,
    },
    /// Tag 1: `[1, counter, client, mark]`
    Join { counter: u64, client: u64, mark: String },
    /// Tag 2: `[2, counter, lineage]`
    Fold { counter: u64, lineage: String },
    /// Tag 3: `[3, counter, client]`
    Leave { counter: u64, client: u64 },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum WireTextRow {
    Edit(u8, u64, u64, u64, Vec<Mutation>),
    Join(u8, u64, u64, String),
    Fold(u8, u64, String),
    Leave(u8, u64, u64),
}

impl From<TextRow> for WireTextRow {
    fn from(row: TextRow) -> Self {
        match row {
            TextRow::Edit {
                counter,
                client,
                seq,
                mutations,
            } => Self::Edit(0, counter, client, seq, mutations),
            TextRow::Join { counter, client, mark } => Self::Join(1, counter, client, mark),
            TextRow::Fold { counter, lineage } => Self::Fold(2, counter, lineage),
            TextRow::Leave { counter, client } => Self::Leave(3, counter, client),
        }
    }
}

impl TryFrom<WireTextRow> for TextRow {
    type Error = String;

    fn try_from(wire: WireTextRow) -> Result<Self, Self::Error> {
        match wire {
            WireTextRow::Edit(0, counter, client, seq, mutations) if counter >= 1 && client >= 1 && seq >= 1 => {
                Ok(Self::Edit {
                    counter,
                    client,
                    seq,
                    mutations,
                })
            }
            WireTextRow::Join(1, counter, client, mark) if counter >= 1 && client >= 1 => {
                Ok(Self::Join { counter, client, mark })
            }
            WireTextRow::Fold(2, counter, lineage) if counter >= 1 => Ok(Self::Fold { counter, lineage }),
            WireTextRow::Leave(3, counter, client) if counter >= 1 && client >= 1 => {
                Ok(Self::Leave { counter, client })
            }
            _ => Err("invalid text row tuple tag or counter/client/seq".into()),
        }
    }
}

impl TextRow {
    pub fn counter(&self) -> u64 {
        match self {
            Self::Edit { counter, .. }
            | Self::Join { counter, .. }
            | Self::Fold { counter, .. }
            | Self::Leave { counter, .. } => *counter,
        }
    }

    pub fn tag(&self) -> u8 {
        match self {
            Self::Edit { .. } => 0,
            Self::Join { .. } => 1,
            Self::Fold { .. } => 2,
            Self::Leave { .. } => 3,
        }
    }
}

/// The log window clients follow (`lineage`, `first` counter before `rows[0]`, and `rows`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextLog {
    pub lineage: String,
    pub first: u64,
    pub rows: Vec<TextRow>,
}

impl TextLog {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Counter of the last row in this window (`first + rows.len()`).
    pub fn tip_counter(&self) -> u64 {
        self.first + self.rows.len() as u64
    }

    /// Validates that every row has strictly monotonic contiguous counter `first + 1 + i`.
    pub fn validate_monotonic(&self) -> Result<(), TextLogError> {
        for (idx, row) in self.rows.iter().enumerate() {
            let expected = self.first + idx as u64 + 1;
            if row.counter() != expected {
                return Err(TextLogError::OutOfOrderCounter {
                    expected,
                    got: row.counter(),
                });
            }
        }
        Ok(())
    }
}

/// Client-visible snapshot answered by `textOpen` (no member marks exposed).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSnapshot {
    pub lineage: String,
    pub counter: u64,
    pub clients: u64,
    pub text: String,
    pub ids: CompactSavedIdList,
}

/// One persisted member tuple `[client, mark, seq, seen]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredMember(pub u64, pub String, pub u64, pub u64);

/// Persisted owner snapshot including membership evidence in join order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSnapshot {
    pub lineage: String,
    pub counter: u64,
    pub clients: u64,
    pub text: String,
    pub ids: CompactSavedIdList,
    pub members: Vec<StoredMember>,
}

/// Response of `textOpen`: snapshot, caller's client number, and last batch seq taken for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextOpened {
    pub snapshot: TextSnapshot,
    pub client: u64,
    pub taken: u64,
}

/// Membership record kept by the owner for deduplicating `(client, seq)` batches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub mark: String,
    pub seq: u64,
    pub seen: u64,
}

/// Insertion-ordered map of client number -> [`Member`] matching JS `Map<number, Member>` iteration and LRU eviction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderedMembers {
    order: Vec<u64>,
    map: HashMap<u64, Member>,
}

impl OrderedMembers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&self, client: u64) -> Option<&Member> {
        self.map.get(&client)
    }

    /// Inserts or updates `client`, preserving existing insertion order on update.
    pub fn insert(&mut self, client: u64, member: Member) {
        if !self.map.contains_key(&client) {
            self.order.push(client);
        }
        self.map.insert(client, member);
    }

    /// Records `(client, seq)` heard at `counter` without changing insertion order.
    pub fn record_take(&mut self, client: u64, seq: u64, counter: u64) {
        if let Some(member) = self.map.get_mut(&client) {
            member.seq = seq;
            member.seen = counter;
        }
    }

    /// Admits a member and evicts the least-recently-heard member if count exceeds `KEEP_MEMBERS`.
    pub fn admit(&mut self, client: u64, mark: String, counter: u64) {
        self.insert(
            client,
            Member {
                mark,
                seq: 0,
                seen: counter,
            },
        );
        if self.map.len() <= KEEP_MEMBERS {
            return;
        }
        let mut oldest: Option<(u64, u64)> = None;
        for &id in &self.order {
            if let Some(m) = self.map.get(&id)
                && oldest.is_none_or(|(_, seen)| m.seen < seen)
            {
                oldest = Some((id, m.seen));
            }
        }
        if let Some((evict_id, _)) = oldest {
            self.remove(evict_id);
        }
    }

    pub fn remove(&mut self, client: u64) -> Option<Member> {
        let removed = self.map.remove(&client);
        if removed.is_some() {
            self.order.retain(|&id| id != client);
        }
        removed
    }

    pub fn iter(&self) -> impl Iterator<Item = (u64, &Member)> {
        self.order.iter().filter_map(|&id| self.map.get(&id).map(|m| (id, m)))
    }
}

/// Errors returned when validating or loading log rows and snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextLogError {
    OutOfOrderCounter { expected: u64, got: u64 },
    IdList(IdListError),
}

impl fmt::Display for TextLogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfOrderCounter { expected, got } => {
                write!(f, "out-of-order log counter: expected {expected}, got {got}")
            }
            Self::IdList(err) => write!(f, "snapshot id list error: {err}"),
        }
    }
}

impl std::error::Error for TextLogError {}

impl From<IdListError> for TextLogError {
    fn from(err: IdListError) -> Self {
        Self::IdList(err)
    }
}

/// A text's state at a counter as held by a client (`members = None`) or mirrored from an owner.
#[derive(Clone, Debug)]
pub struct LogState {
    pub lineage: String,
    pub counter: u64,
    pub clients: u64,
    pub text: TextState,
    pub members: Option<OrderedMembers>,
}

/// The owner's authoritative state (always tracks active members).
#[derive(Clone, Debug)]
pub struct OwnerState {
    pub lineage: String,
    pub counter: u64,
    pub clients: u64,
    pub text: TextState,
    pub members: OrderedMembers,
}

impl OwnerState {
    pub fn as_log_state(&self) -> LogState {
        LogState {
            lineage: self.lineage.clone(),
            counter: self.counter,
            clients: self.clients,
            text: self.text.clone(),
            members: Some(self.members.clone()),
        }
    }
}

/// Result of applying one [`TextRow`] to a [`LogState`].
#[derive(Clone, Debug)]
pub struct RowApplied {
    pub state: LogState,
    pub changes: Vec<TextChange>,
}

/// Result of an owner step producing a new [`OwnerState`] and committed [`TextRow`].
#[derive(Clone, Debug)]
pub struct LogStep {
    pub state: OwnerState,
    pub row: TextRow,
}

/// Applies `row` to `state`, rejecting out-of-order row counters (`row.counter() != state.counter + 1`).
pub fn apply_row_checked(state: &LogState, row: &TextRow) -> Result<RowApplied, TextLogError> {
    let expected = state.counter + 1;
    if row.counter() != expected {
        return Err(TextLogError::OutOfOrderCounter {
            expected,
            got: row.counter(),
        });
    }
    Ok(apply_row(state, row))
}

fn apply_edit_mutations_mut(text: &mut TextState, mutations: &[Mutation]) -> Vec<TextChange> {
    let mut changes = Vec::with_capacity(mutations.len());
    for mutation in mutations {
        if let Some(change) = apply_mutation_mut(text, mutation) {
            changes.push(change);
        }
    }
    changes
}

/// Applies `row` to `state` in place (copy-on-write), returning the applied text changes.
pub fn apply_row_mut(state: &mut LogState, row: &TextRow) -> Vec<TextChange> {
    match row {
        TextRow::Edit {
            counter,
            client,
            seq,
            mutations,
        } => {
            let changes = apply_edit_mutations_mut(&mut state.text, mutations);
            if let Some(members) = state.members.as_mut() {
                members.record_take(*client, *seq, *counter);
            }
            state.counter = *counter;
            changes
        }
        TextRow::Join { counter, client, mark } => {
            if !mark.is_empty()
                && let Some(members) = state.members.as_mut()
            {
                members.admit(*client, mark.clone(), *counter);
            }
            state.counter = *counter;
            state.clients = state.clients.max(*client);
            Vec::new()
        }
        TextRow::Fold { counter, lineage } => {
            state.lineage = lineage.clone();
            state.counter = *counter;
            state.text = folded_text_state(&state.text);
            Vec::new()
        }
        TextRow::Leave { counter, client } => {
            if let Some(members) = state.members.as_mut() {
                members.remove(*client);
            }
            state.counter = *counter;
            Vec::new()
        }
    }
}

/// Applies `row` to `state` (assumed in counter order), returning the updated state and text changes.
pub fn apply_row(state: &LogState, row: &TextRow) -> RowApplied {
    let mut next = state.clone();
    let changes = apply_row_mut(&mut next, row);
    RowApplied { state: next, changes }
}

/// Applies `row` directly to an [`OwnerState`], rejecting out-of-order counters.
pub fn apply_row_owner(state: &OwnerState, row: &TextRow) -> Result<OwnerState, TextLogError> {
    let applied = apply_row_checked(&state.as_log_state(), row)?;
    Ok(OwnerState {
        lineage: applied.state.lineage,
        counter: applied.state.counter,
        clients: applied.state.clients,
        text: applied.state.text,
        members: applied.state.members.unwrap_or_default(),
    })
}

/// Reconstructs a client [`LogState`] from a [`TextSnapshot`].
pub fn state_of_snapshot(snapshot: &TextSnapshot) -> Result<LogState, TextLogError> {
    let ids = IdList::load_compact(&snapshot.ids)?;
    Ok(LogState {
        lineage: snapshot.lineage.clone(),
        counter: snapshot.counter,
        clients: snapshot.clients,
        text: TextState {
            ids,
            text: RopeText::from_text(&snapshot.text),
        },
        members: None,
    })
}

/// Reconstructs an [`OwnerState`] from a persisted [`StoredSnapshot`], preserving member join order.
pub fn state_of_stored(stored: &StoredSnapshot) -> Result<OwnerState, TextLogError> {
    let ids = IdList::load_compact(&stored.ids)?;
    let mut members = OrderedMembers::new();
    for StoredMember(client, mark, seq, seen) in &stored.members {
        members.insert(
            *client,
            Member {
                mark: mark.clone(),
                seq: *seq,
                seen: *seen,
            },
        );
    }
    Ok(OwnerState {
        lineage: stored.lineage.clone(),
        counter: stored.counter,
        clients: stored.clients,
        text: TextState {
            ids,
            text: RopeText::from_text(&stored.text),
        },
        members,
    })
}

/// Serializes `state` into a client-visible [`TextSnapshot`].
pub fn snapshot_of(state: &LogState) -> TextSnapshot {
    TextSnapshot {
        lineage: state.lineage.clone(),
        counter: state.counter,
        clients: state.clients,
        text: state.text.text.as_string(),
        ids: state.text.ids.save_compact(),
    }
}

/// Serializes an [`OwnerState`] into a client-visible [`TextSnapshot`].
pub fn snapshot_of_owner(state: &OwnerState) -> TextSnapshot {
    TextSnapshot {
        lineage: state.lineage.clone(),
        counter: state.counter,
        clients: state.clients,
        text: state.text.text.as_string(),
        ids: state.text.ids.save_compact(),
    }
}

/// Serializes an [`OwnerState`] into a persisted [`StoredSnapshot`].
pub fn stored_of(state: &OwnerState) -> StoredSnapshot {
    let members = state
        .members
        .iter()
        .map(|(client, m)| StoredMember(client, m.mark.clone(), m.seq, m.seen))
        .collect();
    StoredSnapshot {
        lineage: state.lineage.clone(),
        counter: state.counter,
        clients: state.clients,
        text: state.text.text.as_string(),
        ids: state.text.ids.save_compact(),
        members,
    }
}

/// Applies a client batch on the owner in arrival order, omitting dropped mutations from the emitted `EditRow`.
pub fn apply_batch(state: &OwnerState, client: u64, seq: u64, mutations: &[Mutation]) -> LogStep {
    let mut text = state.text.clone();
    let mut applied = Vec::with_capacity(mutations.len());
    for mutation in mutations {
        if apply_mutation_mut(&mut text, mutation).is_some() {
            applied.push(mutation.clone());
        }
    }
    let counter = state.counter + 1;
    let next = OwnerState {
        lineage: state.lineage.clone(),
        counter,
        clients: state.clients,
        text,
        members: state.members.clone(),
    };
    LogStep {
        state: next,
        row: TextRow::Edit {
            counter,
            client,
            seq,
            mutations: applied,
        },
    }
}

/// Allocates a fresh client number (and admits it as a member when `mark` is non-empty).
pub fn joined(state: &OwnerState, mark: &str) -> (LogStep, u64) {
    let counter = state.counter + 1;
    let client = state.clients + 1;
    let mut members = state.members.clone();
    if !mark.is_empty() {
        members.admit(client, mark.to_owned(), counter);
    }
    let next = OwnerState {
        lineage: state.lineage.clone(),
        counter,
        clients: client,
        text: state.text.clone(),
        members,
    };
    (
        LogStep {
            state: next,
            row: TextRow::Join {
                counter,
                client,
                mark: mark.to_owned(),
            },
        },
        client,
    )
}

/// Removes member `client` and emits a `LeaveRow`.
pub fn left(state: &OwnerState, client: u64) -> LogStep {
    let counter = state.counter + 1;
    let mut members = state.members.clone();
    members.remove(client);
    let next = OwnerState {
        lineage: state.lineage.clone(),
        counter,
        clients: state.clients,
        text: state.text.clone(),
        members,
    };
    LogStep {
        state: next,
        row: TextRow::Leave { counter, client },
    }
}

/// Records that `client`'s batch `seq` was committed at `counter`.
pub fn take(state: &mut OwnerState, client: u64, seq: u64, counter: u64) {
    state.members.record_take(client, seq, counter);
}
