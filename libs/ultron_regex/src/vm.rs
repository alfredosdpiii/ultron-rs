//! Dual regex execution engine: linear-time Thompson NFA / PikeVM for regular patterns,
//! plus a step-budgeted backtracking VM for lookarounds and backreferences.

use crate::ast::{Assertion, LookaroundKind, RegexError, chars_equal, is_word_char};
use crate::compiler::{Inst, Program};

const BACKTRACK_STEP_LIMIT: usize = 1_000_000;

/// Executes `program` searching from `start_byte`, returning capture slot offsets on match.
pub fn find_slots(
    program: &Program,
    text: &str,
    start_byte: usize,
) -> Result<Option<Vec<Option<usize>>>, RegexError> {
    if program.needs_backtracker {
        run_backtracker_search(program, text, start_byte)
    } else {
        Ok(run_pike_vm(program, text, start_byte))
    }
}

fn check_assertion(assertion: Assertion, text: &str, byte_pos: usize) -> bool {
    match assertion {
        Assertion::StartText => byte_pos == 0,
        Assertion::EndText => byte_pos == text.len(),
        Assertion::StartLine => byte_pos == 0 || text.as_bytes()[byte_pos - 1] == b'\n',
        Assertion::EndLine => byte_pos == text.len() || text.as_bytes()[byte_pos] == b'\n',
        Assertion::WordBoundary => is_word_boundary(text, byte_pos),
        Assertion::NotWordBoundary => !is_word_boundary(text, byte_pos),
    }
}

fn is_word_boundary(text: &str, byte_pos: usize) -> bool {
    let before = text[..byte_pos].chars().next_back().is_some_and(is_word_char);
    let after = text[byte_pos..].chars().next().is_some_and(is_word_char);
    before != after
}

fn char_matches_inst(inst: &Inst, ch: char) -> bool {
    match inst {
        Inst::Char { ch: target, fold_case } => chars_equal(ch, *target, *fold_case),
        Inst::Any { dot_all } => *dot_all || ch != '\n',
        Inst::Class { class, fold_case } => class.matches(ch, *fold_case),
        _ => false,
    }
}

#[derive(Clone)]
struct Thread {
    pc: usize,
    slots: Vec<Option<usize>>,
}

struct PikeState<'a> {
    program: &'a Program,
    text: &'a str,
    visited: Vec<usize>,
    generation: usize,
}

impl PikeState<'_> {
    fn add_thread(
        &mut self,
        list: &mut Vec<Thread>,
        pc: usize,
        byte_pos: usize,
        slots: Vec<Option<usize>>,
    ) {
        let mut stack = vec![(pc, slots)];

        while let Some((curr_pc, curr_slots)) = stack.pop() {
            if self.visited[curr_pc] == self.generation {
                continue;
            }
            self.visited[curr_pc] = self.generation;
            self.expand_epsilon(list, &mut stack, curr_pc, byte_pos, curr_slots);
        }
    }

    fn expand_epsilon(
        &self,
        list: &mut Vec<Thread>,
        stack: &mut Vec<(usize, Vec<Option<usize>>)>,
        pc: usize,
        byte_pos: usize,
        mut slots: Vec<Option<usize>>,
    ) {
        match &self.program.instructions[pc] {
            Inst::Jump(target) => stack.push((*target, slots)),
            Inst::Split(first, second) => {
                // Push second first so `first` pops and executes with higher priority.
                stack.push((*second, slots.clone()));
                stack.push((*first, slots));
            }
            Inst::Save(slot) => {
                slots[*slot] = Some(byte_pos);
                stack.push((pc + 1, slots));
            }
            Inst::Assert(assertion) => {
                if check_assertion(*assertion, self.text, byte_pos) {
                    stack.push((pc + 1, slots));
                }
            }
            _ => list.push(Thread { pc, slots }),
        }
    }
}

fn run_pike_vm(program: &Program, text: &str, start_byte: usize) -> Option<Vec<Option<usize>>> {
    let slot_count = (program.capture_count + 1) * 2;
    let mut state = PikeState {
        program,
        text,
        visited: vec![0; program.instructions.len()],
        generation: 0,
    };

    let mut boundaries: Vec<usize> = text[start_byte..]
        .char_indices()
        .map(|(rel, _)| start_byte + rel)
        .collect();
    boundaries.push(text.len());

    let mut current: Vec<Thread> = Vec::new();
    let mut next: Vec<Thread> = Vec::new();
    let mut best: Option<Vec<Option<usize>>> = None;

    for byte_pos in boundaries {
        let next_char = text[byte_pos..].chars().next();
        let next_pos = next_char.map_or(byte_pos, |ch| byte_pos + ch.len_utf8());

        if best.is_none() {
            state.generation += 1;
            state.add_thread(&mut current, 0, byte_pos, vec![None; slot_count]);
        }

        if current.is_empty() && best.is_some() {
            break;
        }

        state.generation += 1;
        next.clear();

        for thread in current.drain(..) {
            let inst = &program.instructions[thread.pc];
            if matches!(inst, Inst::Match) {
                best = Some(thread.slots);
                break;
            }
            if let Some(ch) = next_char
                && char_matches_inst(inst, ch)
            {
                state.add_thread(&mut next, thread.pc + 1, next_pos, thread.slots);
            }
        }

        std::mem::swap(&mut current, &mut next);
    }

    best
}

struct Backtracker<'a> {
    text: &'a str,
    steps: usize,
}

impl Backtracker<'_> {
    fn match_at(
        &mut self,
        program: &Program,
        pc: usize,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        self.steps += 1;
        if self.steps > BACKTRACK_STEP_LIMIT {
            return Err(RegexError::BacktrackLimitExceeded);
        }

        match &program.instructions[pc] {
            Inst::Match => Ok(Some(byte_pos)),
            Inst::Jump(target) => self.match_at(program, *target, byte_pos, slots),
            Inst::Save(slot) => self.match_save(program, pc, *slot, byte_pos, slots),
            Inst::Assert(assertion) => self.match_assert(program, pc, *assertion, byte_pos, slots),
            Inst::Split(first, second) => {
                self.match_split(program, *first, *second, byte_pos, slots)
            }
            Inst::Lookaround { kind, subprogram } => {
                self.match_lookaround_inst(program, pc, *kind, subprogram, byte_pos, slots)
            }
            Inst::Backref { group, fold_case } => {
                self.match_backref_inst(program, pc, *group, *fold_case, byte_pos, slots)
            }
            other => self.match_char_inst(program, pc, other, byte_pos, slots),
        }
    }

    fn match_save(
        &mut self,
        program: &Program,
        pc: usize,
        slot: usize,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        let previous = slots[slot];
        slots[slot] = Some(byte_pos);
        let result = self.match_at(program, pc + 1, byte_pos, slots)?;
        if result.is_none() {
            slots[slot] = previous;
        }
        Ok(result)
    }

    fn match_assert(
        &mut self,
        program: &Program,
        pc: usize,
        assertion: Assertion,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        if !check_assertion(assertion, self.text, byte_pos) {
            return Ok(None);
        }
        self.match_at(program, pc + 1, byte_pos, slots)
    }

    fn match_split(
        &mut self,
        program: &Program,
        first: usize,
        second: usize,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        let snapshot = slots.to_vec();
        if let Some(found) = self.match_at(program, first, byte_pos, slots)? {
            return Ok(Some(found));
        }
        slots.copy_from_slice(&snapshot);
        self.match_at(program, second, byte_pos, slots)
    }

    fn match_lookaround_inst(
        &mut self,
        program: &Program,
        pc: usize,
        kind: LookaroundKind,
        subprogram: &Program,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        if !self.eval_lookaround(kind, subprogram, byte_pos, slots)? {
            return Ok(None);
        }
        self.match_at(program, pc + 1, byte_pos, slots)
    }

    fn match_backref_inst(
        &mut self,
        program: &Program,
        pc: usize,
        group: usize,
        fold_case: bool,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        let Some(next_pos) = self.match_backref(group, fold_case, byte_pos, slots) else {
            return Ok(None);
        };
        self.match_at(program, pc + 1, next_pos, slots)
    }

    fn match_char_inst(
        &mut self,
        program: &Program,
        pc: usize,
        inst: &Inst,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<Option<usize>, RegexError> {
        let Some(ch) = self.text[byte_pos..].chars().next() else {
            return Ok(None);
        };
        if !char_matches_inst(inst, ch) {
            return Ok(None);
        }
        self.match_at(program, pc + 1, byte_pos + ch.len_utf8(), slots)
    }

    fn match_backref(
        &self,
        group: usize,
        fold_case: bool,
        byte_pos: usize,
        slots: &[Option<usize>],
    ) -> Option<usize> {
        let start = slots.get(group * 2).copied().flatten()?;
        let end = slots.get(group * 2 + 1).copied().flatten()?;
        let captured = &self.text[start..end];
        let mut cursor = byte_pos;

        for expected in captured.chars() {
            let actual = self.text[cursor..].chars().next()?;
            if !chars_equal(actual, expected, fold_case) {
                return None;
            }
            cursor += actual.len_utf8();
        }
        Some(cursor)
    }

    fn eval_lookaround(
        &mut self,
        kind: LookaroundKind,
        subprogram: &Program,
        byte_pos: usize,
        slots: &mut [Option<usize>],
    ) -> Result<bool, RegexError> {
        let keep_captures = matches!(
            kind,
            LookaroundKind::PositiveAhead | LookaroundKind::PositiveBehind
        );
        let matched = match kind {
            LookaroundKind::PositiveAhead | LookaroundKind::NegativeAhead => {
                self.match_lookahead(subprogram, byte_pos, slots, keep_captures)?
            }
            LookaroundKind::PositiveBehind | LookaroundKind::NegativeBehind => {
                self.match_lookbehind(subprogram, byte_pos, slots, keep_captures)?
            }
        };

        Ok(if keep_captures { matched } else { !matched })
    }

    fn match_lookahead(
        &mut self,
        subprogram: &Program,
        byte_pos: usize,
        slots: &mut [Option<usize>],
        keep_captures: bool,
    ) -> Result<bool, RegexError> {
        let mut sub_slots = slots.to_vec();
        let found = self.match_at(subprogram, 0, byte_pos, &mut sub_slots)?.is_some();
        if found && keep_captures {
            slots.copy_from_slice(&sub_slots);
        }
        Ok(found)
    }

    fn match_lookbehind(
        &mut self,
        subprogram: &Program,
        target_end: usize,
        slots: &mut [Option<usize>],
        keep_captures: bool,
    ) -> Result<bool, RegexError> {
        let candidates = std::iter::once(target_end).chain(
            self.text[..target_end]
                .char_indices()
                .rev()
                .map(|(idx, _)| idx),
        );

        let mut sub_slots = vec![None; slots.len()];
        for (chars_back, start) in candidates.enumerate() {
            if chars_back < subprogram.min_chars {
                continue;
            }
            if subprogram.max_chars.is_some_and(|max| chars_back > max) {
                break;
            }
            sub_slots.copy_from_slice(slots);
            let hit = self.match_at(subprogram, 0, start, &mut sub_slots)? == Some(target_end);
            if !hit {
                continue;
            }
            if keep_captures {
                slots.copy_from_slice(&sub_slots);
            }
            return Ok(true);
        }
        Ok(false)
    }
}

fn run_backtracker_search(
    program: &Program,
    text: &str,
    start_byte: usize,
) -> Result<Option<Vec<Option<usize>>>, RegexError> {
    let slot_count = (program.capture_count + 1) * 2;
    let mut vm = Backtracker { text, steps: 0 };
    let mut slots = vec![None; slot_count];

    let positions = text[start_byte..]
        .char_indices()
        .map(|(rel, _)| start_byte + rel)
        .chain(std::iter::once(text.len()));

    for pos in positions {
        slots.fill(None);
        if vm.match_at(program, 0, pos, &mut slots)?.is_some() {
            return Ok(Some(slots));
        }
    }
    Ok(None)
}
