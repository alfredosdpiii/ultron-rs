//! Embedded package files shipped inside the `ultron` binary: the Python runtime,
//! bundled skills, docs, changelog, HTML export template, and mascot image.

/// One embedded file: its path inside the package directory, its Unix mode, and its bytes.
pub struct Asset {
    pub path: &'static str,
    pub mode: u32,
    pub bytes: &'static [u8],
}

#[cfg(feature = "rattle")]
mod rattle_assets;
#[cfg(feature = "rattle")]
pub use rattle_assets::*;

#[cfg(not(feature = "rattle"))]
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

#[cfg(not(feature = "rattle"))]
/// Secret patterns shared by the output masker and Python runtime.
pub const SECRET_PATTERNS: &str =
    include_str!("../../../../repo/packages/coding-agent/src/ultron/rlm/secret-patterns.json");
#[cfg(not(feature = "rattle"))]
/// Mascot PNG used by interactive easter eggs.
pub const CLANKOLAS_PNG: &[u8] =
    include_bytes!("../../../../repo/packages/coding-agent/src/modes/interactive/assets/clankolas.png");
#[cfg(not(feature = "rattle"))]
pub const EXPORT_HTML_TEMPLATE: &str =
    include_str!("../../../../repo/packages/coding-agent/src/core/export-html/template.html");
#[cfg(not(feature = "rattle"))]
pub const EXPORT_HTML_CSS: &str =
    include_str!("../../../../repo/packages/coding-agent/src/core/export-html/template.css");
#[cfg(not(feature = "rattle"))]
pub const EXPORT_HTML_JS: &str =
    include_str!("../../../../repo/packages/coding-agent/src/core/export-html/template.js");
#[cfg(not(feature = "rattle"))]
pub const MARKED_JS: &str =
    include_str!("../../../../repo/packages/coding-agent/src/core/export-html/vendor/marked.min.js");
#[cfg(not(feature = "rattle"))]
pub const HIGHLIGHT_JS: &str =
    include_str!("../../../../repo/packages/coding-agent/src/core/export-html/vendor/highlight.min.js");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_runtime_and_hash() {
        assert!(!FILES.is_empty());
        assert_eq!(HASH.len(), 64);
        assert!(FILES.iter().any(|asset| asset.path == "src/ultron/rlm/runtime.py"));
        assert!(FILES.iter().any(|asset| asset.path == "CHANGELOG.md"));
        assert!(!SECRET_PATTERNS.is_empty());
        assert!(!CLANKOLAS_PNG.is_empty());
    }
}
