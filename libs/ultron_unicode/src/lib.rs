//! Pure-Rattle Unicode utilities: UTF-16 indexing, JavaScript string whitespace,
//! extended grapheme clusters, word boundaries, terminal display width, and NFC/NFD.

#![forbid(unsafe_code)]

pub mod grapheme;
pub mod js_string;
pub mod normalize;
pub mod utf16;
pub mod width;
pub mod word;

pub use grapheme::{GraphemeIndices, Graphemes, grapheme_count, grapheme_indices, graphemes};
pub use js_string::{
    flatten, is_shell_safe, is_space as is_js_space, shell_quote, strip_json_fence,
    strip_json_fence_loose, trim as js_trim,
};
pub use normalize::{is_nfc, is_nfd, to_nfc, to_nfd};
pub use utf16::{
    cmp as utf16_cmp, head as utf16_head, head_lossy as utf16_head_lossy, len as utf16_len,
    skip as utf16_skip, sort as utf16_sort, tail as utf16_tail,
};
pub use width::{
    char_width, display_width, grapheme_width, strip_ansi, truncate_to_width, visible_width,
};
pub use word::{word_bound_indices, word_bounds, words};
