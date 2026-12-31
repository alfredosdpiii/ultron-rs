//! Installable PWA asset table, exact headers, HTML shell head tags, and CSP directives.

use crate::assets::{
    AssetDisposition, EmbeddedAsset, ICON_192_PNG, ICON_512_PNG, ICON_APPLE_TOUCH_PNG, ICON_FAVICON_SVG,
    MANIFEST_WEBMANIFEST, SERVICE_WORKER_JS,
};

pub const A_DAY: &str = "public, max-age=86400";
pub const SW_CACHE_CONTROL: &str = "no-cache";
pub const SW_SCOPE_HEADER: &str = "/";

pub const INSTALLABLE_HEAD: &[&str] = &[
    r#"<link rel="manifest" href="/manifest.webmanifest?v=3">"#,
    r#"<link rel="icon" href="/icons/favicon.svg" type="image/svg+xml">"#,
    r#"<link rel="apple-touch-icon" href="/icons/apple-touch-icon.png">"#,
    r#"<meta name="color-scheme" content="light dark">"#,
    r##"<meta name="theme-color" media="(prefers-color-scheme: light)" content="#fcfcfc">"##,
    r##"<meta name="theme-color" media="(prefers-color-scheme: dark)" content="#1b1b1b">"##,
    r#"<meta name="apple-mobile-web-app-title" content="Ultron Roam">"#,
    r#"<meta name="mobile-web-app-capable" content="yes">"#,
    r#"<meta name="apple-mobile-web-app-capable" content="yes">"#,
];

pub const INSTALLABLE_PAGE_CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self' ws: wss:; frame-src 'self'; manifest-src 'self'; worker-src 'self'";

pub const INLINE_ASSET_SANDBOX_CSP: &str = "sandbox";

pub fn pwa_asset(path: &str) -> Option<EmbeddedAsset> {
    match path {
        "/manifest.webmanifest" => Some(EmbeddedAsset {
            mime: "application/manifest+json",
            cache_control: A_DAY,
            disposition: AssetDisposition::Inline,
            service_worker_allowed: None,
            bytes: MANIFEST_WEBMANIFEST,
        }),
        "/icons/favicon.svg" => Some(EmbeddedAsset {
            mime: "image/svg+xml",
            cache_control: A_DAY,
            disposition: AssetDisposition::Inline,
            service_worker_allowed: None,
            bytes: ICON_FAVICON_SVG,
        }),
        "/icons/apple-touch-icon.png" | "/apple-touch-icon.png" | "/apple-touch-icon-precomposed.png" => {
            Some(EmbeddedAsset {
                mime: "image/png",
                cache_control: A_DAY,
                disposition: AssetDisposition::Inline,
                service_worker_allowed: None,
                bytes: ICON_APPLE_TOUCH_PNG,
            })
        }
        "/icons/icon-192.png" => Some(EmbeddedAsset {
            mime: "image/png",
            cache_control: A_DAY,
            disposition: AssetDisposition::Inline,
            service_worker_allowed: None,
            bytes: ICON_192_PNG,
        }),
        "/icons/icon-512.png" => Some(EmbeddedAsset {
            mime: "image/png",
            cache_control: A_DAY,
            disposition: AssetDisposition::Inline,
            service_worker_allowed: None,
            bytes: ICON_512_PNG,
        }),
        "/sw.js" => Some(EmbeddedAsset {
            mime: "text/javascript; charset=utf-8",
            cache_control: SW_CACHE_CONTROL,
            disposition: AssetDisposition::Attachment,
            service_worker_allowed: Some(SW_SCOPE_HEADER),
            bytes: SERVICE_WORKER_JS,
        }),
        _ => None,
    }
}

pub fn render_shell_html(title: &str) -> String {
    let head_tags = INSTALLABLE_HEAD.join("\n  ");
    format!(
        "<!doctype html>\n\
         <html lang=\"en\">\n\
         <head>\n\
           <meta charset=\"utf-8\">\n\
           <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
           <title>{title}</title>\n\
           {head_tags}\n\
         </head>\n\
         <body>\n\
           <div id=\"root\"></div>\n\
         </body>\n\
         </html>\n"
    )
}
