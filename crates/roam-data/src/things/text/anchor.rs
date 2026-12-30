//! Anchors, quotes, and fold bridges matching `text-anchor.ts`.

use super::id_list::{ElementId, IdList, IndexBias};
use serde::{Deserialize, Serialize};

/// A stretch of a text named by its lineage, first character id, and last character id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextAnchor {
    pub lineage: String,
    pub start: (String, u64),
    pub end: (String, u64),
}

/// Quoted content of an anchor in the current text, matching `text-anchor.ts` `TextQuote`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TextQuote {
    Text { from: usize, to: usize, text: String },
    Deleted,
}

/// Resolution of an anchor in a client's shown or committed text, matching `text-anchor.ts` `AnchorRange`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum AnchorRange {
    Range { from: usize, to: usize, anchor: TextAnchor },
    Deleted,
    Lost,
}

/// Result of resolving an anchor's ids against a single `IdList`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorPlace {
    Range { from: usize, to: usize },
    Deleted,
    Unknown,
}

/// Result of remapping an anchor across a [`FoldBridge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcrossFold {
    Anchor(TextAnchor),
    Deleted,
    Unknown,
}

/// Captures the exact pre-fold and post-fold `IdList`s of the same text across one fold boundary.
#[derive(Clone, Debug)]
pub struct FoldBridge {
    pub from: String,
    pub into: String,
    pub before: IdList,
    pub after: IdList,
}

/// Constructs a [`TextAnchor`] for present UTF-16 range `[from, to)` (`to > from`).
pub fn anchor_of(ids: &IdList, lineage: &str, from: usize, to: usize) -> Option<TextAnchor> {
    if from >= to || to > ids.len() {
        return None;
    }
    let start = ids.at(from)?;
    let end = ids.at(to - 1)?;
    Some(TextAnchor {
        lineage: lineage.to_owned(),
        start: (start.bunch_id, start.counter),
        end: (end.bunch_id, end.counter),
    })
}

/// Resolves `anchor` (of `ids`' lineage) to UTF-16 offsets in O(log n).
pub fn place_of(ids: &IdList, anchor: &TextAnchor) -> AnchorPlace {
    let start = ElementId::new(&anchor.start.0, anchor.start.1);
    let end = ElementId::new(&anchor.end.0, anchor.end.1);
    let Some(from_i) = ids.index_of(&start, IndexBias::Right) else {
        return AnchorPlace::Unknown;
    };
    let Some(end_i) = ids.index_of(&end, IndexBias::Left) else {
        return AnchorPlace::Unknown;
    };
    let from = from_i as usize;
    let to = (end_i + 1) as usize;
    if to > from {
        AnchorPlace::Range { from, to }
    } else {
        AnchorPlace::Deleted
    }
}

/// Remaps `anchor` from `bridge.from` onto `bridge.into` by exact character position.
pub fn across_fold(bridge: &FoldBridge, anchor: &TextAnchor) -> AcrossFold {
    match place_of(&bridge.before, anchor) {
        AnchorPlace::Unknown => AcrossFold::Unknown,
        AnchorPlace::Deleted => AcrossFold::Deleted,
        AnchorPlace::Range { from, to } => match anchor_of(&bridge.after, &bridge.into, from, to) {
            Some(remapped) => AcrossFold::Anchor(remapped),
            None => AcrossFold::Unknown,
        },
    }
}
