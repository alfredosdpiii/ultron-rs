//! Embedded static assets compiled into `roam-server` via `include_bytes!` (zero disk I/O).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetDisposition {
    Inline,
    Attachment,
}

impl AssetDisposition {
    pub const fn header_value(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Attachment => "attachment",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmbeddedAsset {
    pub mime: &'static str,
    pub cache_control: &'static str,
    pub disposition: AssetDisposition,
    pub service_worker_allowed: Option<&'static str>,
    pub bytes: &'static [u8],
}

pub const MANIFEST_WEBMANIFEST: &[u8] = include_bytes!("../../assets/pwa/manifest.webmanifest");
pub const SERVICE_WORKER_JS: &[u8] = include_bytes!("../../assets/pwa/sw.js");
pub const ICON_APPLE_TOUCH_PNG: &[u8] = include_bytes!("../../assets/pwa/icons/apple-touch-icon.png");
pub const ICON_FAVICON_SVG: &[u8] = include_bytes!("../../assets/pwa/icons/favicon.svg");
pub const ICON_192_PNG: &[u8] = include_bytes!("../../assets/pwa/icons/icon-192.png");
pub const ICON_512_PNG: &[u8] = include_bytes!("../../assets/pwa/icons/icon-512.png");
