//! Stdin sequence splitter and bracketed paste buffer (re-exported from `tui_ansi::stdin_buffer`
//! so `tui_ansi::Terminal` and `tui_input` share the same concrete types).

pub use tui_ansi::stdin_buffer::{StdinBuffer, StdinEvent};
