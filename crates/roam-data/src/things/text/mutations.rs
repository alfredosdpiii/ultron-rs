//! Wire tuple mutations matching `text-mutations.ts` (`InsertNext=0/1`, `InsertNew=2/3`, `Delete=4`).

use super::id_list::{ElementId, IdList, IndexBias};
use super::rope::{RopeText, decode_well_formed_utf16, utf16_len_of};
use serde::{Deserialize, Serialize};

/// Maximum length of a bunch id on the wire (`<client>.<k>` in base 36).
pub const BUNCH_MAX: usize = 32;

/// Extra present characters tolerated inside a delete range before dropping the delete (jot's rule).
pub const DELETE_SLACK: usize = 10;

/// Encodes `n` in lowercase base-36 matching JS `Number.prototype.toString(36)`.
pub fn base36(mut n: u64) -> String {
    if n == 0 {
        return "0".to_owned();
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut buf = Vec::with_capacity(13);
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap_or_default()
}

/// Wire tuple mutation matching `text-mutations.ts`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "WireMutation", into = "WireMutation")]
pub enum Mutation {
    /// Tag 0 (or tag 1 when `in_word = true`): insert after `(bunch, counter)` with ids from `(bunch, counter + 1)`.
    InsertNext {
        in_word: bool,
        bunch: String,
        counter: u64,
        text: String,
    },
    /// Tag 2 (or tag 3 when `in_word = true`): insert after `(after_bunch, after_counter)` with fresh run `(bunch, counter)`.
    InsertNew {
        in_word: bool,
        after_bunch: Option<String>,
        after_counter: u64,
        bunch: String,
        counter: u64,
        text: String,
    },
    /// Tag 4: delete present characters from `(start_bunch, start_counter)` through `(end_bunch, end_counter)`.
    Delete {
        start_bunch: String,
        start_counter: u64,
        end_bunch: String,
        end_counter: u64,
        length: usize,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum WireMutation {
    InsertNext(u8, String, u64, String),
    InsertNew(u8, Option<String>, u64, String, u64, String),
    Delete(u8, String, u64, String, u64, usize),
}

fn check_bunch(bunch: &str) -> Result<(), String> {
    if bunch.is_empty() || bunch.len() > BUNCH_MAX {
        return Err(format!("invalid bunch id length {}", bunch.len()));
    }
    Ok(())
}

impl From<Mutation> for WireMutation {
    fn from(m: Mutation) -> Self {
        match m {
            Mutation::InsertNext {
                in_word,
                bunch,
                counter,
                text,
            } => Self::InsertNext(u8::from(in_word), bunch, counter, text),
            Mutation::InsertNew {
                in_word,
                after_bunch,
                after_counter,
                bunch,
                counter,
                text,
            } => Self::InsertNew(
                if in_word { 3 } else { 2 },
                after_bunch,
                after_counter,
                bunch,
                counter,
                text,
            ),
            Mutation::Delete {
                start_bunch,
                start_counter,
                end_bunch,
                end_counter,
                length,
            } => Self::Delete(4, start_bunch, start_counter, end_bunch, end_counter, length),
        }
    }
}

impl TryFrom<WireMutation> for Mutation {
    type Error = String;

    fn try_from(wire: WireMutation) -> Result<Self, Self::Error> {
        match wire {
            WireMutation::InsertNext(tag @ (0 | 1), bunch, counter, text) => {
                check_bunch(&bunch)?;
                if text.is_empty() {
                    return Err("inserted text must be non-empty".into());
                }
                Ok(Self::InsertNext {
                    in_word: tag == 1,
                    bunch,
                    counter,
                    text,
                })
            }
            WireMutation::InsertNew(tag @ (2 | 3), after_bunch, after_counter, bunch, counter, text) => {
                if let Some(ref b) = after_bunch {
                    check_bunch(b)?;
                }
                check_bunch(&bunch)?;
                if text.is_empty() {
                    return Err("inserted text must be non-empty".into());
                }
                Ok(Self::InsertNew {
                    in_word: tag == 3,
                    after_bunch,
                    after_counter,
                    bunch,
                    counter,
                    text,
                })
            }
            WireMutation::Delete(4, start_bunch, start_counter, end_bunch, end_counter, length) => {
                check_bunch(&start_bunch)?;
                check_bunch(&end_bunch)?;
                if length == 0 {
                    return Err("delete length must be >= 1".into());
                }
                Ok(Self::Delete {
                    start_bunch,
                    start_counter,
                    end_bunch,
                    end_counter,
                    length,
                })
            }
            _ => Err("invalid mutation wire tuple tag".into()),
        }
    }
}

impl Mutation {
    pub fn tag(&self) -> u8 {
        match self {
            Self::InsertNext { in_word: false, .. } => 0,
            Self::InsertNext { in_word: true, .. } => 1,
            Self::InsertNew { in_word: false, .. } => 2,
            Self::InsertNew { in_word: true, .. } => 3,
            Self::Delete { .. } => 4,
        }
    }

    pub fn inserted_text(&self) -> &str {
        match self {
            Self::InsertNext { text, .. } | Self::InsertNew { text, .. } => text,
            Self::Delete { .. } => "",
        }
    }

    pub fn inserted_utf16_len(&self) -> usize {
        utf16_len_of(self.inserted_text())
    }

    /// True if all newly created ids in this mutation belong to bunches prefixed by `prefix`.
    pub fn owns_ids(&self, prefix: &str) -> bool {
        match self {
            Self::InsertNext { bunch, .. } | Self::InsertNew { bunch, .. } => bunch.starts_with(prefix),
            Self::Delete { .. } => true,
        }
    }
}

/// Persistent pair of `IdList` and `RopeText` (`Clone` is O(1)).
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct TextState {
    pub ids: IdList,
    pub text: RopeText,
}

impl TextState {
    pub fn empty() -> Self {
        Self::default()
    }
}

/// Positional change produced by applying a mutation (UTF-16 offsets in the pre-mutation text).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextChange {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

/// Outcome of applying a single [`Mutation`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutationApplied {
    Applied { state: TextState, change: TextChange },
    Dropped,
}

/// Builds a [`TextState`] with one fresh run `(bunch, 0..utf16_len)`.
pub fn state_of(text: &str, bunch: &str) -> TextState {
    if text.is_empty() {
        return TextState::empty();
    }
    let rope = RopeText::from_text(text);
    let ids = IdList::new()
        .insert_after(None, ElementId::new(bunch, 0), rope.utf16_len())
        .unwrap_or_default();
    TextState { ids, text: rope }
}

/// Applies `mutation` to `state` in place (copy-on-write), returning `Some(change)` if applied or `None` if dropped.
pub fn apply_mutation_mut(state: &mut TextState, mutation: &Mutation) -> Option<TextChange> {
    match mutation {
        Mutation::InsertNext {
            in_word,
            bunch,
            counter,
            text,
        } => apply_insert_next_mut(state, bunch, *counter, text, *in_word),
        Mutation::InsertNew {
            in_word,
            after_bunch,
            after_counter,
            bunch,
            counter,
            text,
        } => apply_insert_mut(
            state,
            after_bunch.as_ref().map(|b| ElementId::new(b, *after_counter)).as_ref(),
            ElementId::new(bunch, *counter),
            text,
            *in_word,
        ),
        Mutation::Delete {
            start_bunch,
            start_counter,
            end_bunch,
            end_counter,
            length,
        } => apply_remove_mut(
            state,
            &ElementId::new(start_bunch, *start_counter),
            &ElementId::new(end_bunch, *end_counter),
            *length,
        ),
    }
}

/// Applies `mutation` to `state`, dropping any unanchorable, duplicate, in-word-orphaned,
/// slack-violating, or surrogate-splitting mutation.
pub fn apply_mutation(state: &TextState, mutation: &Mutation) -> MutationApplied {
    let mut next = state.clone();
    match apply_mutation_mut(&mut next, mutation) {
        Some(change) => MutationApplied::Applied { state: next, change },
        None => MutationApplied::Dropped,
    }
}

fn apply_insert_next_mut(
    state: &mut TextState,
    bunch: &str,
    counter: u64,
    text: &str,
    in_word: bool,
) -> Option<TextChange> {
    let next_counter = counter.checked_add(1)?;
    let after = ElementId::new(bunch, counter);
    apply_insert_mut(state, Some(&after), ElementId::new(bunch, next_counter), text, in_word)
}

/// Applies an insert given raw UTF-16 code units, dropping lone surrogates identically to JS `isWellFormed()`.
pub fn apply_raw_utf16_insert(
    state: &TextState,
    after: Option<&ElementId>,
    id: ElementId,
    units: &[u16],
    in_word: bool,
) -> MutationApplied {
    let Some(content) = decode_well_formed_utf16(units) else {
        return MutationApplied::Dropped;
    };
    let mut next = state.clone();
    match apply_insert_mut(&mut next, after, id, &content, in_word) {
        Some(change) => MutationApplied::Applied { state: next, change },
        None => MutationApplied::Dropped,
    }
}

fn apply_insert_mut(
    state: &mut TextState,
    after: Option<&ElementId>,
    id: ElementId,
    content: &str,
    in_word: bool,
) -> Option<TextChange> {
    let content_len = utf16_len_of(content);
    if content_len == 0 || id.bunch_id.is_empty() || id.bunch_id.len() > BUNCH_MAX {
        return None;
    }
    let text = &mut state.text;
    let at = state
        .ids
        .insert_after_indexed_mut(after, id, content_len, in_word, |pos| !text.splits_pair(pos))?;
    if !text.insert_utf16_mut(at, content) {
        return None;
    }
    Some(TextChange {
        from: at,
        to: at,
        insert: content.to_owned(),
    })
}

fn apply_remove_mut(state: &mut TextState, start: &ElementId, end: &ElementId, length: usize) -> Option<TextChange> {
    if length == 0 {
        return None;
    }
    let from = state.ids.index_of(start, IndexBias::Right)? as usize;
    let to = (state.ids.index_of(end, IndexBias::Left)? + 1) as usize;
    if to <= from || to - from > length.saturating_add(DELETE_SLACK) {
        return None;
    }
    if state.text.splits_pair(from) || state.text.splits_pair(to) {
        return None;
    }
    let next_text = state.text.replace_utf16(from, to, "")?;
    state.ids.delete_present_range_mut(from, to);
    state.text = next_text;
    Some(TextChange {
        from,
        to,
        insert: String::new(),
    })
}

/// Builds a `Delete` mutation covering present UTF-16 indices `[from, to)` (`to > from`).
pub fn delete_of(ids: &IdList, from: usize, to: usize) -> Option<Mutation> {
    if from >= to || to > ids.len() {
        return None;
    }
    let start = ids.at(from)?;
    let end = ids.at(to - 1)?;
    Some(Mutation::Delete {
        start_bunch: start.bunch_id,
        start_counter: start.counter,
        end_bunch: end.bunch_id,
        end_counter: end.counter,
        length: to - from,
    })
}
