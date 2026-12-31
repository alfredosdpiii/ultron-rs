//! Header sanitization, Roam credential stripping, hop-by-hop filtering,
//! cross-origin isolation headers, and safe redirect rewriting for proxied forwards.

use crate::identity::{TOKEN_PROTOCOL_PREFIX, URL_TOKEN_PARAM};
use std::collections::HashSet;

const HDR_HOST: &str = "host";
const HDR_COOKIE: &str = "cookie";
const HDR_CONNECTION: &str = "connection";
const HDR_UPGRADE: &str = "upgrade";
const HDR_WS_PROTOCOL: &str = "sec-websocket-protocol";
const HDR_LOCATION: &str = "location";

const HOP_BY_HOP_HEADERS: &[&str] = &[
    HDR_CONNECTION,
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "trailers",
    "transfer-encoding",
    HDR_UPGRADE,
];

const ROAM_AUTH_HEADERS: &[&str] = &["authorization", "proxy-authorization", "x-roam-forward-grant"];

const ROAM_AUTH_HEADER_PREFIXES: &[&str] = &["x-roam-", "x-ultron-roam-"];

const ROAM_WS_TOKEN_PREFIXES: &[&str] = &[TOKEN_PROTOCOL_PREFIX, "roam.token."];

fn is_roam_auth_header(lower_name: &str) -> bool {
    ROAM_AUTH_HEADERS.contains(&lower_name)
        || ROAM_AUTH_HEADER_PREFIXES
            .iter()
            .any(|prefix| lower_name.starts_with(prefix))
}

const ROAM_COOKIE_PREFIXES: &[&str] = &[
    "roam_session",
    "roam-session",
    "ultron_roam_",
    "ultron-roam-",
    "roam_token",
    "__host-roam",
    "__secure-roam",
];

#[derive(Clone, Copy, Debug)]
pub struct ForwardOriginContext<'a> {
    pub upstream_host: &'a str,
    pub upstream_port: u16,
    pub forward_public_origin: &'a str,
    pub proxy_prefix: Option<&'a str>,
}

fn connection_listed_headers(headers: &[(String, String)]) -> HashSet<String> {
    headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case(HDR_CONNECTION))
        .flat_map(|(_, value)| value.split(','))
        .map(|token| token.trim().to_ascii_lowercase())
        .filter(|token| !token.is_empty())
        .collect()
}

pub fn strip_roam_cookies(raw_cookie_header: &str) -> Option<String> {
    let kept: Vec<&str> = raw_cookie_header
        .split(';')
        .map(str::trim)
        .filter(|pair| {
            let name = pair
                .split_once('=')
                .map_or(*pair, |(k, _)| k)
                .trim()
                .to_ascii_lowercase();
            !name.is_empty() && !ROAM_COOKIE_PREFIXES.iter().any(|p| name.starts_with(p))
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join("; "))
}

pub fn strip_roam_ws_subprotocols(raw: &str) -> Option<String> {
    let kept: Vec<&str> = raw
        .split(',')
        .map(str::trim)
        .filter(|p| {
            if p.is_empty() {
                return false;
            }
            let lower = p.to_ascii_lowercase();
            !ROAM_WS_TOKEN_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
        })
        .collect();
    (!kept.is_empty()).then(|| kept.join(", "))
}

/// Strips Roam query tokens (`ultron-roam-token`) from a forwarded path+query target.
pub fn sanitize_upstream_target(path: &str, query: Option<&str>) -> String {
    let clean_path = if path.is_empty() { "/" } else { path };
    let Some(q) = query else {
        return clean_path.to_owned();
    };
    let kept: Vec<&str> = q
        .split('&')
        .filter(|pair| {
            !pair.is_empty()
                && !pair
                    .split_once('=')
                    .map_or(*pair, |(k, _)| k)
                    .eq_ignore_ascii_case(URL_TOKEN_PARAM)
        })
        .collect();
    if kept.is_empty() {
        clean_path.to_owned()
    } else {
        format!("{clean_path}?{}", kept.join("&"))
    }
}

/// Produces the sanitized header list sent to the upstream application.
/// Enforces `InvOriginCredentialsStripped`: no Roam bearer tokens, Roam session cookies,
/// or hop-by-hop headers (except valid WebSocket upgrade headers) reach the upstream app.
pub fn sanitize_upstream_request_headers(
    headers: &[(String, String)],
    upstream_host: &str,
    upstream_port: u16,
    is_ws_upgrade: bool,
) -> Vec<(String, String)> {
    let conn_tokens = connection_listed_headers(headers);
    let mut out = Vec::with_capacity(headers.len() + 3);
    let host_header = if upstream_host.contains(':') {
        format!("[{upstream_host}]:{upstream_port}")
    } else {
        format!("{upstream_host}:{upstream_port}")
    };
    out.push(("Host".to_owned(), host_header));

    for (raw_name, value) in headers {
        let lower = raw_name.to_ascii_lowercase();
        let kept = match lower.as_str() {
            HDR_HOST => None,
            h if is_roam_auth_header(h) => None,
            HDR_COOKIE => strip_roam_cookies(value).map(|v| ("Cookie".to_owned(), v)),
            HDR_WS_PROTOCOL => strip_roam_ws_subprotocols(value).map(|v| ("Sec-WebSocket-Protocol".to_owned(), v)),
            h if HOP_BY_HOP_HEADERS.contains(&h) || conn_tokens.contains(h) => None,
            _ => Some((raw_name.clone(), value.clone())),
        };
        if let Some(pair) = kept {
            out.push(pair);
        }
    }

    if is_ws_upgrade {
        out.push(("Connection".to_owned(), "Upgrade".to_owned()));
        out.push(("Upgrade".to_owned(), "websocket".to_owned()));
    } else {
        out.push(("Connection".to_owned(), "close".to_owned()));
    }
    out
}

/// Rewrites an upstream `Location` header so redirects stay within the forward's origin
/// and never carry Roam auth query parameters.
pub fn sanitize_redirect_location(location: &str, ctx: ForwardOriginContext<'_>) -> String {
    let trimmed = location.trim();
    let upstream_http = format!("http://{}:{}", ctx.upstream_host, ctx.upstream_port);
    let upstream_localhost = format!("http://localhost:{}", ctx.upstream_port);
    let prefix = ctx.proxy_prefix.unwrap_or(ctx.forward_public_origin);

    let rewritten = if let Some(rest) = trimmed
        .strip_prefix(&upstream_http)
        .or_else(|| trimmed.strip_prefix(&upstream_localhost))
    {
        let suffix = if rest.is_empty() { "/" } else { rest };
        format!("{prefix}{suffix}")
    } else if trimmed.starts_with('/') {
        match ctx.proxy_prefix {
            Some(p) if !trimmed.starts_with(p) => format!("{p}{trimmed}"),
            _ => trimmed.to_owned(),
        }
    } else {
        trimmed.to_owned()
    };

    match rewritten.split_once('?') {
        Some((base, q)) => sanitize_upstream_target(base, Some(q)),
        None => rewritten,
    }
}

/// Filters hop-by-hop response headers, rewrites upstream redirects safely, and attaches
/// cross-origin isolation headers so the proxied app stays isolated from Roam.
pub fn sanitize_downstream_response_headers(
    headers: &[(String, String)],
    ctx: ForwardOriginContext<'_>,
    is_ws_upgrade: bool,
) -> Vec<(String, String)> {
    let conn_tokens = connection_listed_headers(headers);
    let mut out = Vec::with_capacity(headers.len() + 4);

    for (raw_name, value) in headers {
        let lower = raw_name.to_ascii_lowercase();
        let ws_keep = is_ws_upgrade && matches!(lower.as_str(), HDR_CONNECTION | HDR_UPGRADE);
        if !ws_keep && (HOP_BY_HOP_HEADERS.contains(&lower.as_str()) || conn_tokens.contains(&lower)) {
            continue;
        }
        if lower == HDR_LOCATION {
            out.push(("Location".to_owned(), sanitize_redirect_location(value, ctx)));
        } else {
            out.push((raw_name.clone(), value.clone()));
        }
    }

    if !is_ws_upgrade {
        out.push(("Connection".to_owned(), "close".to_owned()));
        out.push(("Cross-Origin-Opener-Policy".to_owned(), "same-origin".to_owned()));
        out.push(("Cross-Origin-Resource-Policy".to_owned(), "same-origin".to_owned()));
        out.push(("Referrer-Policy".to_owned(), "no-referrer".to_owned()));
    }
    out
}
