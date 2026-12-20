//! Unified facade re-exporting the split `tui-ansi`, `tui-input`, `tui-highlight`,
//! and `tui-widgets` crates under the upstream `tui` module layout.

#![forbid(unsafe_code)]

pub use tui_ansi::{
    frame, kitty_image, main_screen, proc, render_debug, renderer, screen, terminal,
    terminal_colors, tty_writer, utils,
};
pub use tui_highlight::{highlight, hljs, latex, markdown, marked, word_segment};
pub use tui_input::{
    clipboard, clipboard_copy, clipboard_image, editing, fuzzy, input, keybindings,
    keybindings_file, keyboard_protocol, keys, mouse, service, stdin_buffer,
};
pub use tui_widgets::{
    attachments, autocomplete, components, editor, fullscreen, image, overlay, scroll_view,
    select, viewport, vim, vim_editor,
};

pub use tui_ansi::utils::{truncate_to_width, visible_width, wrap_text_with_ansi};
pub use tui_widgets::components::{Component, Container, Panel, Spacer, Text, TruncatedText};
