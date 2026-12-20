//! TUI widget, prompt editor, Vim modal editing, scroll view, overlay compositing,
//! viewport diff renderer, fullscreen transcript viewport, attachments, and inline images.

#![forbid(unsafe_code)]

pub mod attachments;
pub mod autocomplete;
pub mod components;
pub mod editor;
pub mod fullscreen;
pub mod image;
pub mod overlay;
pub mod scroll_view;
pub mod select;
pub mod viewport;
pub mod vim;
pub mod vim_editor;

pub use attachments::*;
pub use autocomplete::*;
pub use components::*;
pub use editor::{AUTOCOMPLETE_DEBOUNCE_MS, AutocompleteWaker, Editor, TextChunk, word_wrap_line};
pub use fullscreen::*;
pub use image::*;
pub use overlay::*;
pub use scroll_view::*;
pub use select::*;
pub use viewport::*;
pub use vim::*;
pub use vim_editor::*;
