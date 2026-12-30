//! UTF-16 `ChangeSet` matching CodeMirror 6 (`@codemirror/state`) compose/invert/map/apply semantics.

use super::rope::{RopeText, common_stretch_utf16, slice_str_utf16, utf16_len_of};

/// A single replacement on a document, using UTF-16 code-unit offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSpec {
    pub from: usize,
    pub to: usize,
    pub insert: String,
}

impl ChangeSpec {
    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self {
            from: at,
            to: at,
            insert: text.into(),
        }
    }

    pub fn delete(from: usize, to: usize) -> Self {
        Self {
            from,
            to,
            insert: String::new(),
        }
    }

    pub fn replace(from: usize, to: usize, insert: impl Into<String>) -> Self {
        Self {
            from,
            to,
            insert: insert.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Section {
    Retain(usize),
    Replace { del: usize, ins: String, ins_u16: usize },
}

#[derive(Default)]
struct SectionBuf {
    sections: Vec<Section>,
    new_len: usize,
}

impl SectionBuf {
    fn with_capacity(cap: usize) -> Self {
        Self {
            sections: Vec::with_capacity(cap),
            new_len: 0,
        }
    }

    fn retain(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.new_len += n;
        if let Some(Section::Retain(prev)) = self.sections.last_mut() {
            *prev += n;
        } else {
            self.sections.push(Section::Retain(n));
        }
    }

    fn replace(&mut self, del: usize, ins: &str, ins_u16: usize) {
        if del == 0 && ins_u16 == 0 {
            return;
        }
        self.new_len += ins_u16;
        if let Some(Section::Replace {
            del: p_del,
            ins: p_ins,
            ins_u16: p_u16,
        }) = self.sections.last_mut()
        {
            *p_del += del;
            p_ins.push_str(ins);
            *p_u16 += ins_u16;
            return;
        }
        self.sections.push(Section::Replace {
            del,
            ins: ins.to_owned(),
            ins_u16,
        });
    }

    fn finish(self, len: usize) -> ChangeSet {
        ChangeSet {
            sections: self.sections,
            len,
            new_len: self.new_len,
        }
    }
}

/// Composable, invertible, mappable UTF-16 change set over a document of known length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSet {
    sections: Vec<Section>,
    len: usize,
    new_len: usize,
}

struct ComposeLeft<'a> {
    sections: &'a [Section],
    idx: usize,
    retain: bool,
    del: usize,
    ins_off: usize,
    out: usize,
}

impl<'a> ComposeLeft<'a> {
    fn new(sections: &'a [Section]) -> Self {
        let mut cursor = Self {
            sections,
            idx: 0,
            retain: true,
            del: 0,
            ins_off: 0,
            out: 0,
        };
        cursor.load();
        cursor
    }

    fn done(&self) -> bool {
        self.idx >= self.sections.len()
    }

    fn is_pure_delete(&self) -> bool {
        !self.done() && !self.retain && self.out == 0
    }

    fn load(&mut self) {
        let Some(sec) = self.sections.get(self.idx) else {
            return;
        };
        match sec {
            Section::Retain(n) => {
                self.retain = true;
                self.del = *n;
                self.ins_off = 0;
                self.out = *n;
            }
            Section::Replace { del, ins_u16, .. } => {
                self.retain = false;
                self.del = *del;
                self.ins_off = 0;
                self.out = *ins_u16;
            }
        }
    }

    fn advance(&mut self, buf: &mut SectionBuf) {
        if !self.retain && self.del > 0 {
            buf.replace(self.del, "", 0);
        }
        self.idx += 1;
        self.load();
    }

    fn consume(&mut self, step: usize, buf: &mut SectionBuf) {
        self.out -= step;
        if self.out == 0 {
            self.advance(buf);
        }
    }

    fn take_slice(&mut self, step: usize) -> Option<&'a str> {
        let Section::Replace { ins, .. } = &self.sections[self.idx] else {
            return None;
        };
        let slice = slice_str_utf16(ins, self.ins_off, self.ins_off + step)?;
        self.ins_off += step;
        Some(slice)
    }
}

struct InputCursor<'a> {
    sections: &'a [Section],
    idx: usize,
    retain: bool,
    rem_in: usize,
    ins_pending: bool,
}

impl<'a> InputCursor<'a> {
    fn new(sections: &'a [Section]) -> Self {
        let mut cursor = Self {
            sections,
            idx: 0,
            retain: true,
            rem_in: 0,
            ins_pending: false,
        };
        cursor.load();
        cursor
    }

    fn done(&self) -> bool {
        self.idx >= self.sections.len()
    }

    fn is_pure_insert(&self) -> bool {
        !self.done() && !self.retain && self.rem_in == 0
    }

    fn load(&mut self) {
        let Some(sec) = self.sections.get(self.idx) else {
            return;
        };
        match sec {
            Section::Retain(n) => {
                self.retain = true;
                self.rem_in = *n;
                self.ins_pending = false;
            }
            Section::Replace { del, ins_u16, .. } => {
                self.retain = false;
                self.rem_in = *del;
                self.ins_pending = *ins_u16 > 0;
            }
        }
    }

    fn flush_replace(&mut self, del: usize, buf: &mut SectionBuf) {
        if self.ins_pending
            && let Some(Section::Replace { ins, ins_u16, .. }) = self.sections.get(self.idx)
        {
            buf.replace(del, ins, *ins_u16);
            self.ins_pending = false;
        } else {
            buf.replace(del, "", 0);
        }
    }

    fn flush_retain(&mut self, buf: &mut SectionBuf) {
        if self.ins_pending
            && let Some(Section::Replace { ins_u16, .. }) = self.sections.get(self.idx)
        {
            buf.retain(*ins_u16);
            self.ins_pending = false;
        }
    }

    fn advance(&mut self) {
        self.idx += 1;
        self.load();
    }

    fn consume_replace(&mut self, step: usize, buf: &mut SectionBuf) {
        self.rem_in -= step;
        if self.rem_in == 0 {
            if !self.retain {
                self.flush_replace(0, buf);
            }
            self.advance();
        }
    }

    fn consume_retain(&mut self, step: usize, buf: &mut SectionBuf) {
        self.rem_in -= step;
        if self.rem_in == 0 {
            if !self.retain {
                self.flush_retain(buf);
            }
            self.advance();
        }
    }
}

impl ChangeSet {
    pub fn empty(length: usize) -> Self {
        let mut buf = SectionBuf::with_capacity(1);
        buf.retain(length);
        buf.finish(length)
    }

    /// Builds a `ChangeSet` from non-overlapping `specs` on a document of UTF-16 `length`.
    pub fn of(specs: &[ChangeSpec], length: usize) -> Option<Self> {
        let mut sorted: Vec<&ChangeSpec> = specs.iter().collect();
        sorted.sort_by_key(|s| (s.from, s.to));
        let mut buf = SectionBuf::with_capacity(sorted.len() * 2 + 1);
        let mut pos = 0usize;
        for spec in sorted {
            if spec.from < pos || spec.to < spec.from || spec.to > length {
                return None;
            }
            buf.retain(spec.from - pos);
            buf.replace(spec.to - spec.from, &spec.insert, utf16_len_of(&spec.insert));
            pos = spec.to;
        }
        buf.retain(length - pos);
        Some(buf.finish(length))
    }

    pub fn from_single(from: usize, to: usize, insert: &str, length: usize) -> Option<Self> {
        if from > to || to > length {
            return None;
        }
        let mut buf = SectionBuf::with_capacity(3);
        buf.retain(from);
        buf.replace(to - from, insert, utf16_len_of(insert));
        buf.retain(length - to);
        Some(buf.finish(length))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn new_len(&self) -> usize {
        self.new_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sections.iter().all(|s| matches!(s, Section::Retain(_)))
    }

    /// Calls `f(from_a, to_a, from_b, to_b, inserted)` for every changed stretch in document order.
    pub fn iter_changes(&self, mut f: impl FnMut(usize, usize, usize, usize, &str)) {
        let mut pos_a = 0usize;
        let mut pos_b = 0usize;
        for sec in &self.sections {
            match sec {
                Section::Retain(n) => {
                    pos_a += *n;
                    pos_b += *n;
                }
                Section::Replace { del, ins, ins_u16 } => {
                    f(pos_a, pos_a + *del, pos_b, pos_b + *ins_u16, ins);
                    pos_a += *del;
                    pos_b += *ins_u16;
                }
            }
        }
    }

    /// Applies this change set to `doc` in O(changes * log n).
    pub fn apply(&self, doc: &RopeText) -> Option<RopeText> {
        if doc.utf16_len() != self.len {
            return None;
        }
        if self.is_empty() {
            return Some(doc.clone());
        }
        let mut cur = doc.clone();
        let mut pos_b = 0usize;
        for sec in &self.sections {
            match sec {
                Section::Retain(n) => pos_b += *n,
                Section::Replace { del, ins, ins_u16 } => {
                    cur = cur.replace_utf16(pos_b, pos_b + *del, ins)?;
                    pos_b += *ins_u16;
                }
            }
        }
        Some(cur)
    }

    /// Inverts this change set relative to `doc` (the document before applying `self`).
    pub fn invert(&self, doc: &RopeText) -> Option<Self> {
        if doc.utf16_len() != self.len {
            return None;
        }
        let mut buf = SectionBuf::with_capacity(self.sections.len());
        let mut pos_a = 0usize;
        for sec in &self.sections {
            match sec {
                Section::Retain(n) => {
                    buf.retain(*n);
                    pos_a += *n;
                }
                Section::Replace { del, ins_u16, .. } => {
                    let removed = if *del == 0 {
                        String::new()
                    } else {
                        doc.slice_utf16(pos_a, pos_a + *del)?
                    };
                    buf.replace(*ins_u16, &removed, *del);
                    pos_a += *del;
                }
            }
        }
        Some(buf.finish(self.new_len))
    }

    /// Maps a UTF-16 position `pos` through this change set (`assoc < 0` sticks left, `assoc > 0` sticks right).
    pub fn map_pos(&self, pos: usize, assoc: i8) -> usize {
        let clamped = pos.min(self.len);
        let mut pos_a = 0usize;
        let mut pos_b = 0usize;
        for sec in &self.sections {
            match sec {
                Section::Retain(n) => {
                    if clamped <= pos_a + *n {
                        return pos_b + (clamped - pos_a);
                    }
                    pos_a += *n;
                    pos_b += *n;
                }
                Section::Replace { del, ins_u16, .. } => {
                    let end_a = pos_a + *del;
                    if clamped <= end_a {
                        return if assoc < 0 { pos_b } else { pos_b + *ins_u16 };
                    }
                    pos_a = end_a;
                    pos_b += *ins_u16;
                }
            }
        }
        pos_b
    }

    /// Composes `self` (A -> B) followed by `other` (B -> C), producing (A -> C).
    pub fn compose(&self, other: &Self) -> Option<Self> {
        if self.new_len != other.len {
            return None;
        }
        if self.is_empty() {
            return Some(other.clone());
        }
        if other.is_empty() {
            return Some(self.clone());
        }
        let mut buf = SectionBuf::with_capacity(self.sections.len() + other.sections.len());
        let mut left = ComposeLeft::new(&self.sections);
        let mut right = InputCursor::new(&other.sections);

        while !left.done() || !right.done() {
            if left.is_pure_delete() {
                left.advance(&mut buf);
                continue;
            }
            if right.is_pure_insert() {
                right.flush_replace(0, &mut buf);
                right.advance();
                continue;
            }
            let step = left.out.min(right.rem_in);
            match (left.retain, right.retain) {
                (true, true) => buf.retain(step),
                (true, false) => right.flush_replace(step, &mut buf),
                (false, true) => {
                    let slice = left.take_slice(step)?;
                    buf.replace(left.del, slice, step);
                    left.del = 0;
                }
                (false, false) => {
                    let del = left.del;
                    left.del = 0;
                    left.ins_off += step;
                    right.flush_replace(del, &mut buf);
                }
            }
            left.consume(step, &mut buf);
            right.consume_replace(step, &mut buf);
        }
        Some(buf.finish(self.len))
    }

    /// Maps `self` over `other` (both starting on the same document length), matching CodeMirror `self.map(other, before)`.
    pub fn map(&self, other: &Self, before: bool) -> Option<Self> {
        if self.len != other.len {
            return None;
        }
        if other.is_empty() {
            return Some(self.clone());
        }
        if self.is_empty() {
            return Some(Self::empty(other.new_len));
        }
        let mut buf = SectionBuf::with_capacity(self.sections.len() + other.sections.len());
        let mut a = InputCursor::new(&self.sections);
        let mut b = InputCursor::new(&other.sections);

        while !a.done() || !b.done() {
            if drain_pure_inserts(&mut a, &mut b, before, &mut buf) {
                continue;
            }
            let step = a.rem_in.min(b.rem_in);
            emit_mapped_overlap(&mut a, &mut b, step, before, &mut buf);
            a.consume_replace(step, &mut buf);
            b.consume_retain(step, &mut buf);
        }
        Some(buf.finish(other.new_len))
    }
}

fn drain_pure_inserts(a: &mut InputCursor<'_>, b: &mut InputCursor<'_>, before: bool, buf: &mut SectionBuf) -> bool {
    if a.is_pure_insert() && (before || !b.is_pure_insert()) {
        a.flush_replace(0, buf);
        a.advance();
        return true;
    }
    if b.is_pure_insert() {
        b.flush_retain(buf);
        b.advance();
        return true;
    }
    false
}

fn emit_mapped_overlap(
    a: &mut InputCursor<'_>,
    b: &mut InputCursor<'_>,
    step: usize,
    before: bool,
    buf: &mut SectionBuf,
) {
    match (a.retain, b.retain) {
        (true, true) => buf.retain(step),
        (true, false) if !before => b.flush_retain(buf),
        (true, false) => {}
        (false, true) => a.flush_replace(step, buf),
        (false, false) if before => a.flush_replace(0, buf),
        (false, false) => {
            b.flush_retain(buf);
            a.flush_replace(0, buf);
        }
    }
}

fn compose_pair_round(sets: &[ChangeSet]) -> Option<Vec<ChangeSet>> {
    let mut next = Vec::with_capacity(sets.len().div_ceil(2));
    for chunk in sets.chunks(2) {
        match chunk {
            [a, b] => next.push(a.compose(b)?),
            [only] => next.push(only.clone()),
            _ => {}
        }
    }
    Some(next)
}

/// Composes sequential changes pairwise in O(k log k), matching `sequential` in `text-client.ts`.
pub fn sequential_changes(changes: &[(usize, usize, &str)], length: usize) -> Option<ChangeSet> {
    if changes.is_empty() {
        return Some(ChangeSet::empty(length));
    }
    let mut sets = Vec::with_capacity(changes.len());
    let mut cur_len = length;
    for &(from, to, insert) in changes {
        let cs = ChangeSet::from_single(from, to, insert, cur_len)?;
        cur_len = cs.new_len();
        sets.push(cs);
    }
    while sets.len() > 1 {
        sets = compose_pair_round(&sets)?;
    }
    sets.into_iter().next()
}

fn trim_one_stretch(from_a: usize, to_a: usize, inserted: &str, before: &RopeText) -> Option<Option<ChangeSpec>> {
    let removed = before.slice_utf16(from_a, to_a)?;
    let rem_len = to_a - from_a;
    let ins_len = utf16_len_of(inserted);
    let (head, tail) = common_stretch_utf16(&removed, inserted);
    if head + tail == rem_len && head + tail == ins_len {
        return Some(None);
    }
    let slice = slice_str_utf16(inserted, head, ins_len - tail)?;
    Some(Some(ChangeSpec {
        from: from_a + head,
        to: to_a - tail,
        insert: slice.to_owned(),
    }))
}

/// Trims identical prefix/suffix from each changed stretch in `changes` relative to `before`.
pub fn trimmed_changes(changes: &ChangeSet, before: &RopeText) -> Option<ChangeSet> {
    let mut specs = Vec::new();
    let mut ok = true;
    changes.iter_changes(|from_a, to_a, _from_b, _to_b, inserted| {
        if !ok {
            return;
        }
        match trim_one_stretch(from_a, to_a, inserted, before) {
            Some(Some(spec)) => specs.push(spec),
            Some(None) => {}
            None => ok = false,
        }
    });
    if !ok || specs.is_empty() {
        return None;
    }
    ChangeSet::of(&specs, before.utf16_len())
}

/// Single-stretch `ChangeSet` from `a` to `b` (exact parity with `changeOf` in `text-mutations.ts`).
pub fn change_of(a: &str, b: &str) -> ChangeSet {
    let a_len = utf16_len_of(a);
    let b_len = utf16_len_of(b);
    let (head, tail) = common_stretch_utf16(a, b);
    if head + tail >= a_len && head + tail >= b_len {
        return ChangeSet::empty(a_len);
    }
    let slice = slice_str_utf16(b, head, b_len - tail).unwrap_or("");
    ChangeSet::from_single(head, a_len - tail, slice, a_len).unwrap_or_else(|| ChangeSet::empty(a_len))
}
