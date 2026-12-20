//! Keyboard parsing, mouse decoding, stdin buffering, keybindings, fuzzy matching,
//! single-line editing, and CLI/OSC 52 clipboard support for the Ultron TUI.

#![forbid(unsafe_code)]

pub mod clipboard;
pub mod clipboard_copy;
pub mod clipboard_image;
pub mod editing;
pub mod fuzzy;
pub mod input;
pub mod keybindings;
pub mod keybindings_file;
pub mod keyboard_protocol;
pub mod keys;
pub mod mouse;
pub mod service;
pub mod stdin_buffer;

pub use clipboard::*;
pub use clipboard_copy::*;
pub use clipboard_image::*;
pub use editing::*;
pub use fuzzy::*;
pub use input::*;
pub use keybindings::*;
pub use keybindings_file::*;
pub use keyboard_protocol::*;
pub use keys::*;
pub use mouse::*;
pub use service::*;
pub use stdin_buffer::*;
pub use tui_ansi::proc;
