//! Compiles a parsed regex AST into flat NFA / VM bytecode.

use crate::ast::{Assertion, CharClass, Expr, LookaroundKind, ParsedPattern, RegexError};

/// Single bytecode instruction for both the linear-time PikeVM and bounded backtracker.
#[derive(Debug, Clone)]
pub enum Inst {
    Char { ch: char, fold_case: bool },
    Any { dot_all: bool },
    Class { class: CharClass, fold_case: bool },
    Assert(Assertion),
    Split(usize, usize),
    Jump(usize),
    Save(usize),
    Lookaround { kind: LookaroundKind, subprogram: Box<Program> },
    Backref { group: usize, fold_case: bool },
    Match,
}

/// Compiled regex bytecode program.
#[derive(Debug, Clone)]
pub struct Program {
    pub instructions: Vec<Inst>,
    pub capture_count: usize,
    pub capture_names: Vec<(String, usize)>,
    pub needs_backtracker: bool,
    pub min_chars: usize,
    pub max_chars: Option<usize>,
}

fn expr_char_bounds(expr: &Expr) -> (usize, Option<usize>) {
    match expr {
        Expr::Empty | Expr::Assert(_) | Expr::Lookaround { .. } => (0, Some(0)),
        Expr::Literal { .. } | Expr::Any { .. } | Expr::Class { .. } => (1, Some(1)),
        Expr::Group { expr, .. } => expr_char_bounds(expr),
        Expr::Concat(items) => {
            let mut min_total = 0usize;
            let mut max_total = Some(0usize);
            for item in items {
                let (lo, hi) = expr_char_bounds(item);
                min_total = min_total.saturating_add(lo);
                max_total = max_total.zip(hi).map(|(a, b)| a.saturating_add(b));
            }
            (min_total, max_total)
        }
        Expr::Alt(branches) => {
            let mut min_total = usize::MAX;
            let mut max_total = Some(0usize);
            for branch in branches {
                let (lo, hi) = expr_char_bounds(branch);
                min_total = min_total.min(lo);
                max_total = max_total.zip(hi).map(|(a, b)| a.max(b));
            }
            if branches.is_empty() {
                (0, Some(0))
            } else {
                (min_total, max_total)
            }
        }
        Expr::Repeat { expr, min, max, .. } => {
            let (lo, hi) = expr_char_bounds(expr);
            let min_total = lo.saturating_mul(*min);
            let max_total = max.zip(hi).map(|(m, h)| h.saturating_mul(m));
            (min_total, max_total)
        }
        Expr::Backref { .. } => (0, None),
    }
}

/// Compiles a parsed regex into bytecode, validating backreference group numbers.
pub fn compile(parsed: &ParsedPattern) -> Result<Program, RegexError> {
    let mut compiler = Compiler {
        instructions: Vec::new(),
        capture_count: parsed.capture_count,
    };

    compiler.emit(Inst::Save(0));
    compiler.compile_expr(&parsed.expr)?;
    compiler.emit(Inst::Save(1));
    compiler.emit(Inst::Match);
    let (min_chars, max_chars) = expr_char_bounds(&parsed.expr);

    Ok(Program {
        instructions: compiler.instructions,
        capture_count: parsed.capture_count,
        capture_names: parsed.capture_names.clone(),
        needs_backtracker: parsed.uses_backtracking,
        min_chars,
        max_chars,
    })
}

fn compile_subprogram(expr: &Expr, capture_count: usize) -> Result<Program, RegexError> {
    let mut compiler = Compiler {
        instructions: Vec::new(),
        capture_count,
    };
    compiler.compile_expr(expr)?;
    compiler.emit(Inst::Match);
    let (min_chars, max_chars) = expr_char_bounds(expr);

    Ok(Program {
        instructions: compiler.instructions,
        capture_count,
        capture_names: Vec::new(),
        needs_backtracker: true,
        min_chars,
        max_chars,
    })
}

struct Compiler {
    instructions: Vec<Inst>,
    capture_count: usize,
}

impl Compiler {
    fn emit(&mut self, inst: Inst) -> usize {
        let pc = self.instructions.len();
        self.instructions.push(inst);
        pc
    }

    fn patch(&mut self, pc: usize, inst: Inst) {
        self.instructions[pc] = inst;
    }

    fn compile_expr(&mut self, expr: &Expr) -> Result<(), RegexError> {
        match expr {
            Expr::Empty => {}
            Expr::Literal { ch, fold_case } => {
                self.emit(Inst::Char { ch: *ch, fold_case: *fold_case });
            }
            Expr::Any { dot_all } => {
                self.emit(Inst::Any { dot_all: *dot_all });
            }
            Expr::Class { class, fold_case } => {
                self.emit(Inst::Class {
                    class: class.clone(),
                    fold_case: *fold_case,
                });
            }
            Expr::Assert(assertion) => {
                self.emit(Inst::Assert(*assertion));
            }
            Expr::Group { index, expr } => self.compile_group(*index, expr)?,
            Expr::Concat(items) => {
                for item in items {
                    self.compile_expr(item)?;
                }
            }
            Expr::Alt(branches) => self.compile_alt(branches)?,
            Expr::Repeat { expr, min, max, greedy } => {
                self.compile_repeat(expr, *min, *max, *greedy)?;
            }
            Expr::Lookaround { kind, expr } => {
                let sub = compile_subprogram(expr, self.capture_count)?;
                self.emit(Inst::Lookaround {
                    kind: *kind,
                    subprogram: Box::new(sub),
                });
            }
            Expr::Backref { group, fold_case } => {
                self.compile_backref(*group, *fold_case)?;
            }
        }
        Ok(())
    }

    fn compile_backref(&mut self, group: usize, fold_case: bool) -> Result<(), RegexError> {
        if group == 0 || group > self.capture_count {
            return Err(RegexError::InvalidBackreference(group));
        }
        self.emit(Inst::Backref { group, fold_case });
        Ok(())
    }

    fn compile_group(&mut self, index: Option<usize>, inner: &Expr) -> Result<(), RegexError> {
        if let Some(group_idx) = index {
            self.emit(Inst::Save(group_idx * 2));
            self.compile_expr(inner)?;
            self.emit(Inst::Save(group_idx * 2 + 1));
        } else {
            self.compile_expr(inner)?;
        }
        Ok(())
    }

    fn compile_alt(&mut self, branches: &[Expr]) -> Result<(), RegexError> {
        if branches.is_empty() {
            return Ok(());
        }

        let mut end_jumps = Vec::with_capacity(branches.len().saturating_sub(1));
        for (index, branch) in branches.iter().enumerate() {
            let is_last = index + 1 == branches.len();
            if is_last {
                self.compile_expr(branch)?;
                continue;
            }

            let split_pc = self.emit(Inst::Split(0, 0));
            let left_start = self.instructions.len();
            self.compile_expr(branch)?;
            end_jumps.push(self.emit(Inst::Jump(0)));
            let right_start = self.instructions.len();
            self.patch(split_pc, Inst::Split(left_start, right_start));
        }

        let done_pc = self.instructions.len();
        for jump_pc in end_jumps {
            self.patch(jump_pc, Inst::Jump(done_pc));
        }
        Ok(())
    }

    fn compile_repeat(
        &mut self,
        inner: &Expr,
        min: usize,
        max: Option<usize>,
        greedy: bool,
    ) -> Result<(), RegexError> {
        for _ in 0..min {
            self.compile_expr(inner)?;
        }

        match max {
            Some(upper) => {
                for _ in min..upper {
                    self.compile_optional(inner, greedy)?;
                }
            }
            None => self.compile_unbounded_tail(inner, greedy)?,
        }
        Ok(())
    }

    fn compile_optional(&mut self, inner: &Expr, greedy: bool) -> Result<(), RegexError> {
        let split_pc = self.emit(Inst::Split(0, 0));
        let body_start = self.instructions.len();
        self.compile_expr(inner)?;
        let done_pc = self.instructions.len();

        let split = if greedy {
            Inst::Split(body_start, done_pc)
        } else {
            Inst::Split(done_pc, body_start)
        };
        self.patch(split_pc, split);
        Ok(())
    }

    fn compile_unbounded_tail(&mut self, inner: &Expr, greedy: bool) -> Result<(), RegexError> {
        let loop_pc = self.emit(Inst::Split(0, 0));
        let body_start = self.instructions.len();
        self.compile_expr(inner)?;
        self.emit(Inst::Jump(loop_pc));
        let done_pc = self.instructions.len();

        let split = if greedy {
            Inst::Split(body_start, done_pc)
        } else {
            Inst::Split(done_pc, body_start)
        };
        self.patch(loop_pc, split);
        Ok(())
    }
}
