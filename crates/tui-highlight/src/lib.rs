//! Syntax highlighting, Markdown lexing and rendering, LaTeX terminal layout, and
//! Unicode word segmentation for the Ultron TUI.

#![forbid(unsafe_code)]

pub mod highlight;
pub mod hljs;
pub mod latex;
pub mod markdown;
pub mod marked;
pub mod word_segment;

pub use highlight::{
    HighlightColors, HighlightStream, highlight_code, highlight_lines, supports_language, warm,
    warmed,
};
pub use latex::{render_latex, render_latex_token};
pub use markdown::{
    DefaultTextStyle, HighlightFn, ListItem, Markdown, MarkdownOptions, MarkdownTheme, StyleFn,
    Token, trim_partial_closing_fences,
};
pub use marked::{lex, lex_work, markdown_tokens};
pub use word_segment::word_segments;
