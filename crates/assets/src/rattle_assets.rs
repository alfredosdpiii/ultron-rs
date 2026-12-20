use crate::Asset;

pub const FILES: &[Asset] = &[];
pub const HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";
pub const CHECKOUT: Option<&str> = None;

/// Secret patterns shared by the output masker and Python runtime.
pub const SECRET_PATTERNS: &str = include_str!("secret-patterns.json");
/// Mascot PNG used by interactive easter eggs.
pub const CLANKOLAS_PNG: &[u8] = &[];
pub const EXPORT_HTML_TEMPLATE: &str = "";
pub const EXPORT_HTML_CSS: &str = "";
pub const EXPORT_HTML_JS: &str = "";
pub const MARKED_JS: &str = "";
pub const HIGHLIGHT_JS: &str = "";
