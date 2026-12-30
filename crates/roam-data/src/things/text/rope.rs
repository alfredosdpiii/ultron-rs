//! Persistent O(log n) UTF-16-indexed text rope matching CodeMirror `Text` semantics.

use std::fmt;
use std::sync::Arc;

const MAX_LEAF_BYTES: usize = 1024;
const SPLIT_LEAF_BYTES: usize = 512;

/// Whether UTF-16 code unit `code` is a high (leading) surrogate (`0xD800..=0xDBFF`).
#[inline]
pub fn is_high_surrogate(code: u16) -> bool {
    (0xD800..=0xDBFF).contains(&code)
}

/// Whether UTF-16 code unit `code` is a low (trailing) surrogate (`0xDC00..=0xDFFF`).
#[inline]
pub fn is_low_surrogate(code: u16) -> bool {
    (0xDC00..=0xDFFF).contains(&code)
}

/// Whether `units` is well-formed UTF-16 (no lone high or low surrogates), matching JS `String.prototype.isWellFormed`.
pub fn is_well_formed_utf16(units: &[u16]) -> bool {
    let mut i = 0;
    while i < units.len() {
        let code = units[i];
        if is_high_surrogate(code) {
            if units.get(i + 1).is_none_or(|&next| !is_low_surrogate(next)) {
                return false;
            }
            i += 2;
        } else if is_low_surrogate(code) {
            return false;
        } else {
            i += 1;
        }
    }
    true
}

/// Decodes `units` to a UTF-8 `String` only when well-formed UTF-16.
pub fn decode_well_formed_utf16(units: &[u16]) -> Option<String> {
    is_well_formed_utf16(units)
        .then(|| String::from_utf16(units).ok())
        .flatten()
}

/// Length of a Rust UTF-8 string in UTF-16 code units.
#[inline]
pub fn utf16_len_of(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

/// Converts a UTF-16 code-unit offset inside `s` to its UTF-8 byte offset, or `None` if out of bounds or mid-surrogate.
pub fn utf16_to_utf8_offset(s: &str, utf16_offset: usize) -> Option<usize> {
    if s.is_ascii() {
        return (utf16_offset <= s.len()).then_some(utf16_offset);
    }
    let mut u16_pos = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if u16_pos == utf16_offset {
            return Some(byte_idx);
        }
        let step = ch.len_utf16();
        if u16_pos + step > utf16_offset {
            return None;
        }
        u16_pos += step;
    }
    (u16_pos == utf16_offset).then_some(s.len())
}

/// Slices `s` by UTF-16 code-unit offsets `[from, to)`, returning `None` if out of bounds or mid-surrogate.
pub fn slice_str_utf16(s: &str, from: usize, to: usize) -> Option<&str> {
    if from > to {
        return None;
    }
    let b_from = utf16_to_utf8_offset(s, from)?;
    let b_to = utf16_to_utf8_offset(s, to)?;
    s.get(b_from..b_to)
}

/// Returns the UTF-16 code unit at `utf16_offset` within `s`, if in bounds.
pub fn utf16_code_unit_at(s: &str, utf16_offset: usize) -> Option<u16> {
    if s.is_ascii() {
        return s.as_bytes().get(utf16_offset).map(|&b| u16::from(b));
    }
    let mut u16_pos = 0usize;
    for ch in s.chars() {
        let step = ch.len_utf16();
        if utf16_offset < u16_pos + step {
            let mut buf = [0u16; 2];
            let encoded = ch.encode_utf16(&mut buf);
            return Some(encoded[utf16_offset - u16_pos]);
        }
        u16_pos += step;
    }
    None
}

fn common_prefix_suffix<T: Eq>(a: &[T], b: &[T]) -> (usize, usize) {
    let shorter = a.len().min(b.len());
    let head = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let max_tail = shorter - head;
    let tail = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(max_tail)
        .take_while(|(x, y)| x == y)
        .count();
    (head, tail)
}

/// Shared prefix (`head`) and non-overlapping suffix (`tail`) of `a` and `b` in UTF-16 code units,
/// never ending between halves of a surrogate pair (exact parity with `commonStretch` in `text-mutations.ts`).
pub fn common_stretch_utf16(a: &str, b: &str) -> (usize, usize) {
    if a.is_ascii() && b.is_ascii() {
        return common_prefix_suffix(a.as_bytes(), b.as_bytes());
    }
    let au: Vec<u16> = a.encode_utf16().collect();
    let bu: Vec<u16> = b.encode_utf16().collect();
    let (mut head, mut tail) = common_prefix_suffix(&au, &bu);
    if head > 0 && is_high_surrogate(au[head - 1]) {
        head -= 1;
    }
    if tail > 0 && is_low_surrogate(au[au.len() - tail]) {
        tail -= 1;
    }
    (head, tail)
}

type SplitNodes = (Option<Arc<Node>>, Option<Arc<Node>>);

#[derive(Clone, Debug)]
enum Node {
    Leaf {
        text: Arc<str>,
        utf16_len: usize,
    },
    Branch {
        left: Arc<Node>,
        right: Arc<Node>,
        height: u8,
        utf16_len: usize,
        utf8_len: usize,
    },
}

impl Node {
    #[inline]
    fn leaf(s: &str) -> Arc<Self> {
        Arc::new(Self::Leaf {
            text: Arc::from(s),
            utf16_len: utf16_len_of(s),
        })
    }

    #[inline]
    fn utf16_len(&self) -> usize {
        match self {
            Self::Leaf { utf16_len, .. } | Self::Branch { utf16_len, .. } => *utf16_len,
        }
    }

    #[inline]
    fn utf8_len(&self) -> usize {
        match self {
            Self::Leaf { text, .. } => text.len(),
            Self::Branch { utf8_len, .. } => *utf8_len,
        }
    }

    #[inline]
    fn height(&self) -> u8 {
        match self {
            Self::Leaf { .. } => 1,
            Self::Branch { height, .. } => *height,
        }
    }

    fn branch(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        let height = left.height().max(right.height()).saturating_add(1);
        let utf16_len = left.utf16_len() + right.utf16_len();
        let utf8_len = left.utf8_len() + right.utf8_len();
        Arc::new(Self::Branch {
            left,
            right,
            height,
            utf16_len,
            utf8_len,
        })
    }

    fn rotate_right(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        let Self::Branch {
            left: ll, right: lr, ..
        } = left.as_ref()
        else {
            return Self::branch(left, right);
        };
        if ll.height() >= lr.height() {
            return Self::branch(Arc::clone(ll), Self::branch(Arc::clone(lr), right));
        }
        if let Self::Branch {
            left: lrl, right: lrr, ..
        } = lr.as_ref()
        {
            return Self::branch(
                Self::branch(Arc::clone(ll), Arc::clone(lrl)),
                Self::branch(Arc::clone(lrr), right),
            );
        }
        Self::branch(left, right)
    }

    fn rotate_left(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        let Self::Branch {
            left: rl, right: rr, ..
        } = right.as_ref()
        else {
            return Self::branch(left, right);
        };
        if rr.height() >= rl.height() {
            return Self::branch(Self::branch(left, Arc::clone(rl)), Arc::clone(rr));
        }
        if let Self::Branch {
            left: rll, right: rlr, ..
        } = rl.as_ref()
        {
            return Self::branch(
                Self::branch(left, Arc::clone(rll)),
                Self::branch(Arc::clone(rlr), Arc::clone(rr)),
            );
        }
        Self::branch(left, right)
    }

    fn balance(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        if left.height() > right.height() + 1 {
            Self::rotate_right(left, right)
        } else if right.height() > left.height() + 1 {
            Self::rotate_left(left, right)
        } else {
            Self::branch(left, right)
        }
    }

    fn concat(left: Option<Arc<Self>>, right: Option<Arc<Self>>) -> Option<Arc<Self>> {
        match (left, right) {
            (None, r) => r,
            (l, None) => l,
            (Some(l), Some(r)) => {
                if let (Self::Leaf { text: lt, .. }, Self::Leaf { text: rt, .. }) = (l.as_ref(), r.as_ref())
                    && lt.len() + rt.len() <= MAX_LEAF_BYTES
                {
                    let mut merged = String::with_capacity(lt.len() + rt.len());
                    merged.push_str(lt);
                    merged.push_str(rt);
                    return Some(Self::leaf(&merged));
                }
                Some(Self::join(l, r))
            }
        }
    }

    fn join(left: Arc<Self>, right: Arc<Self>) -> Arc<Self> {
        if left.height() > right.height() + 1
            && let Self::Branch {
                left: ll, right: lr, ..
            } = left.as_ref()
        {
            return Self::balance(Arc::clone(ll), Self::join(Arc::clone(lr), right));
        }
        if right.height() > left.height() + 1
            && let Self::Branch {
                left: rl, right: rr, ..
            } = right.as_ref()
        {
            return Self::balance(Self::join(left, Arc::clone(rl)), Arc::clone(rr));
        }
        Self::branch(left, right)
    }

    fn from_str(s: &str) -> Option<Arc<Self>> {
        if s.is_empty() {
            return None;
        }
        if s.len() <= MAX_LEAF_BYTES {
            return Some(Self::leaf(s));
        }
        let mut leaves = Vec::new();
        let mut start = 0usize;
        while start < s.len() {
            let mut end = (start + SPLIT_LEAF_BYTES).min(s.len());
            while end < s.len() && !s.is_char_boundary(end) {
                end += 1;
            }
            leaves.push(Self::leaf(&s[start..end]));
            start = end;
        }
        Self::from_leaves(&leaves)
    }

    fn from_leaves(leaves: &[Arc<Self>]) -> Option<Arc<Self>> {
        match leaves.len() {
            0 => None,
            1 => Some(Arc::clone(&leaves[0])),
            n => {
                let mid = n / 2;
                Self::concat(Self::from_leaves(&leaves[..mid]), Self::from_leaves(&leaves[mid..]))
            }
        }
    }

    fn split_leaf(text: &str, utf16_pos: usize) -> Option<SplitNodes> {
        let byte_idx = utf16_to_utf8_offset(text, utf16_pos)?;
        let left = (byte_idx > 0).then(|| Self::leaf(&text[..byte_idx]));
        let right = (byte_idx < text.len()).then(|| Self::leaf(&text[byte_idx..]));
        Some((left, right))
    }

    fn split_at(node: &Arc<Self>, utf16_pos: usize) -> Option<SplitNodes> {
        if utf16_pos == 0 {
            return Some((None, Some(Arc::clone(node))));
        }
        if utf16_pos == node.utf16_len() {
            return Some((Some(Arc::clone(node)), None));
        }
        match node.as_ref() {
            Self::Leaf { text, .. } => Self::split_leaf(text, utf16_pos),
            Self::Branch { left, right, .. } => {
                let l_len = left.utf16_len();
                if utf16_pos < l_len {
                    let (ll, lr) = Self::split_at(left, utf16_pos)?;
                    Some((ll, Self::concat(lr, Some(Arc::clone(right)))))
                } else {
                    let (rl, rr) = Self::split_at(right, utf16_pos - l_len)?;
                    Some((Self::concat(Some(Arc::clone(left)), rl), rr))
                }
            }
        }
    }

    fn insert_leaf(
        text: &mut Arc<str>,
        utf16_len: &mut usize,
        utf16_pos: usize,
        insert: &str,
        ins_u16: usize,
    ) -> Option<Option<Arc<Self>>> {
        let byte_idx = utf16_to_utf8_offset(text, utf16_pos)?;
        let mut merged = String::with_capacity(text.len() + insert.len());
        merged.push_str(&text[..byte_idx]);
        merged.push_str(insert);
        merged.push_str(&text[byte_idx..]);
        if merged.len() <= MAX_LEAF_BYTES {
            *text = Arc::from(merged);
            *utf16_len += ins_u16;
            return Some(None);
        }
        let mid = merged.ceil_char_boundary(merged.len() / 2);
        Some(Some(Self::branch(
            Self::leaf(&merged[..mid]),
            Self::leaf(&merged[mid..]),
        )))
    }

    fn refresh_branch(&mut self) -> Option<Arc<Self>> {
        let Self::Branch {
            left,
            right,
            height,
            utf16_len,
            utf8_len,
        } = self
        else {
            return None;
        };
        if left.height() > right.height() + 1 || right.height() > left.height() + 1 {
            return Some(Self::balance(Arc::clone(left), Arc::clone(right)));
        }
        *height = left.height().max(right.height()).saturating_add(1);
        *utf16_len = left.utf16_len() + right.utf16_len();
        *utf8_len = left.utf8_len() + right.utf8_len();
        None
    }

    fn insert_in_place(arc: &mut Arc<Self>, utf16_pos: usize, insert: &str, ins_u16: usize) -> Option<()> {
        let node = Arc::make_mut(arc);
        let replacement = match node {
            Self::Leaf { text, utf16_len } => Self::insert_leaf(text, utf16_len, utf16_pos, insert, ins_u16)?,
            Self::Branch { left, right, .. } => {
                let l_len = left.utf16_len();
                if utf16_pos <= l_len {
                    Self::insert_in_place(left, utf16_pos, insert, ins_u16)?;
                } else {
                    Self::insert_in_place(right, utf16_pos - l_len, insert, ins_u16)?;
                }
                node.refresh_branch()
            }
        };
        if let Some(rebalanced) = replacement {
            *arc = rebalanced;
        }
        Some(())
    }

    fn code_unit_at(&self, utf16_pos: usize) -> Option<u16> {
        match self {
            Self::Leaf { text, .. } => utf16_code_unit_at(text, utf16_pos),
            Self::Branch { left, right, .. } => {
                let l_len = left.utf16_len();
                if utf16_pos < l_len {
                    left.code_unit_at(utf16_pos)
                } else {
                    right.code_unit_at(utf16_pos - l_len)
                }
            }
        }
    }

    fn push_slice(&self, from: usize, to: usize, out: &mut String) -> bool {
        if from >= to {
            return true;
        }
        match self {
            Self::Leaf { text, utf16_len } => {
                if from == 0 && to == *utf16_len {
                    out.push_str(text);
                    return true;
                }
                let Some(slice) = slice_str_utf16(text, from, to) else {
                    return false;
                };
                out.push_str(slice);
                true
            }
            Self::Branch { left, right, .. } => {
                let l_len = left.utf16_len();
                if to <= l_len {
                    left.push_slice(from, to, out)
                } else if from >= l_len {
                    right.push_slice(from - l_len, to - l_len, out)
                } else {
                    left.push_slice(from, l_len, out) && right.push_slice(0, to - l_len, out)
                }
            }
        }
    }

    fn push_all(&self, out: &mut String) {
        match self {
            Self::Leaf { text, .. } => out.push_str(text),
            Self::Branch { left, right, .. } => {
                left.push_all(out);
                right.push_all(out);
            }
        }
    }
}

/// Persistent O(log n) UTF-16-indexed text rope (`Clone` is O(1)).
#[derive(Clone, Default)]
pub struct RopeText {
    root: Option<Arc<Node>>,
}

impl RopeText {
    pub fn empty() -> Self {
        Self { root: None }
    }

    pub fn from_text(s: &str) -> Self {
        Self {
            root: Node::from_str(s),
        }
    }

    #[inline]
    pub fn utf16_len(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.utf16_len())
    }

    #[inline]
    pub fn utf8_len(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.utf8_len())
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn code_unit_at(&self, utf16_pos: usize) -> Option<u16> {
        let root = self.root.as_ref()?;
        (utf16_pos < root.utf16_len())
            .then(|| root.code_unit_at(utf16_pos))
            .flatten()
    }

    /// Whether UTF-16 offset `at` falls between the high and low halves of a surrogate pair.
    pub fn splits_pair(&self, at: usize) -> bool {
        if at == 0 || at >= self.utf16_len() || self.utf8_len() == self.utf16_len() {
            return false;
        }
        self.code_unit_at(at - 1).is_some_and(is_high_surrogate) && self.code_unit_at(at).is_some_and(is_low_surrogate)
    }

    /// Extracts UTF-16 range `[from, to)` as a `String`, returning `None` if out of bounds or splitting a surrogate pair.
    pub fn slice_utf16(&self, from: usize, to: usize) -> Option<String> {
        if from > to || to > self.utf16_len() {
            return None;
        }
        if from == to {
            return Some(String::new());
        }
        let mut out = String::new();
        self.root.as_ref()?.push_slice(from, to, &mut out).then_some(out)
    }

    /// Splits the rope at UTF-16 offset `pos`, returning `None` if out of bounds or mid-surrogate.
    pub fn split_utf16(&self, pos: usize) -> Option<(Self, Self)> {
        if pos > self.utf16_len() {
            return None;
        }
        let Some(root) = &self.root else {
            return Some((Self::empty(), Self::empty()));
        };
        let (l, r) = Node::split_at(root, pos)?;
        Some((Self { root: l }, Self { root: r }))
    }

    /// Inserts `insert` at UTF-16 offset `pos` in place (copy-on-write), returning `false` on invalid offset.
    pub fn insert_utf16_mut(&mut self, pos: usize, insert: &str) -> bool {
        if pos <= self.utf16_len() && !insert.is_empty() && insert.len() <= SPLIT_LEAF_BYTES {
            let Some(root) = self.root.as_mut() else {
                self.root = Node::from_str(insert);
                return true;
            };
            return Node::insert_in_place(root, pos, insert, utf16_len_of(insert)).is_some();
        }
        let Some(next) = self.replace_utf16(pos, pos, insert) else {
            return false;
        };
        *self = next;
        true
    }

    /// Replaces UTF-16 range `[from, to)` with `insert`, returning `None` if out of bounds or splitting a surrogate pair.
    pub fn replace_utf16(&self, from: usize, to: usize, insert: &str) -> Option<Self> {
        if from > to || to > self.utf16_len() {
            return None;
        }
        let (left, rest) = self.split_utf16(from)?;
        let (_, right) = rest.split_utf16(to - from)?;
        let mid = Node::from_str(insert);
        Some(Self {
            root: Node::concat(Node::concat(left.root, mid), right.root),
        })
    }

    pub fn as_string(&self) -> String {
        let mut out = String::with_capacity(self.utf8_len());
        if let Some(root) = &self.root {
            root.push_all(&mut out);
        }
        out
    }

    /// Content equality independent of internal tree shape.
    pub fn eq_content(&self, other: &Self) -> bool {
        self.utf16_len() == other.utf16_len()
            && self.utf8_len() == other.utf8_len()
            && self.as_string() == other.as_string()
    }
}

impl From<&str> for RopeText {
    fn from(s: &str) -> Self {
        Self::from_text(s)
    }
}

impl From<String> for RopeText {
    fn from(s: String) -> Self {
        Self::from_text(&s)
    }
}

impl fmt::Display for RopeText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_string())
    }
}

impl fmt::Debug for RopeText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.as_string(), f)
    }
}

impl PartialEq for RopeText {
    fn eq(&self, other: &Self) -> bool {
        self.eq_content(other)
    }
}

impl Eq for RopeText {}
