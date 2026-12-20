//! The judge seat: closed-set decisions (choice, yes/no, score, number) asked of a small decision
//! model, for batch and background work such as dreaming over memories, checking review findings
//! or classifying relations. It never sits on a turn's own path: the model asks it on purpose
//! (`judge.decide` in the REPL) and `ultron judge bench` measures it.
//!
//! SubQ (Snap) answers first, Jev (TypeSafe) and a self-hosted d1 server when it cannot, then
//! `judge.fallbackModel`; an answer that is not sure enough is escalated to a model of another
//! family, else marked for review ([`seat`]). Requests use the System One format, which SubQ, Jev
//! and d1 share ([`question`]); HTTP goes through [`blocking_http`]; spend is settled in the
//! session's usage ledger.

pub mod backend;
pub mod bench;
pub mod chat;
pub mod module;
pub mod question;
pub mod seat;

pub use backend::{Backend, D1, Failure, Jev, Reply, Spend, Subq};
pub use chat::{Chat, ChatModel, DispatchChat};
pub use module::JudgeModule;
pub use question::{Answer, Kind, Question};
pub use seat::{Receipt, Rung, Seat, SeatDeps, SpendLedger, Verdict};
