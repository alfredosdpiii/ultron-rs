//! ANSI escape handling, terminal display width, word wrapping, frame markers,
//! alternate/main screen painters, OSC 11 probing, and terminal I/O foundation.

#![forbid(unsafe_code)]

pub mod frame;
pub mod keyboard_protocol;
pub mod kitty_image;
pub mod main_screen;
pub mod proc;
pub mod render_debug;
pub mod renderer;
pub mod screen;
pub mod stdin_buffer;
mod tables;
pub mod terminal;
pub mod terminal_colors;
pub mod tty_writer;
pub mod utils;

pub use frame::*;
pub use keyboard_protocol::*;
pub use kitty_image::*;
pub use main_screen::MainScreen;
pub use render_debug::*;
pub use renderer::{LineTooWide, Renderer};
pub use screen::{AltScreen, StackEntry, allocate_stack_sizes, crop_images, stack_lines};
pub use stdin_buffer::{StdinBuffer, StdinEvent};
pub use terminal::*;
pub use terminal_colors::*;
pub use tty_writer::*;
pub use utils::*;
