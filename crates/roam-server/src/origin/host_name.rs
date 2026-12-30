//! Host name normalization (`host_name_of`), `ListenHost`, and single-pass HTTP authority parsing.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

pub const LISTEN_HOSTS: [&str; 2] = ["127.0.0.1", "0.0.0.0"];
pub const HOSTS_MAX: usize = 32;
pub const HOST_NAME_MAX_BYTES: usize = 260;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListenHost {
    #[serde(rename = "127.0.0.1")]
    Loopback,
    #[serde(rename = "0.0.0.0")]
    AnyIpv4,
}

impl ListenHost {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loopback => LISTEN_HOSTS[0],
            Self::AnyIpv4 => LISTEN_HOSTS[1],
        }
    }

    pub const fn ipv4(self) -> Ipv4Addr {
        match self {
            Self::Loopback => Ipv4Addr::LOCALHOST,
            Self::AnyIpv4 => Ipv4Addr::UNSPECIFIED,
        }
    }

    pub const fn is_loopback(self) -> bool {
        matches!(self, Self::Loopback)
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let addr = raw.trim().parse::<Ipv4Addr>().ok()?;
        if addr == Ipv4Addr::LOCALHOST {
            Some(Self::Loopback)
        } else if addr == Ipv4Addr::UNSPECIFIED {
            Some(Self::AnyIpv4)
        } else {
            None
        }
    }
}

impl fmt::Display for ListenHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ListenHost {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("expected one of `127.0.0.1` or `0.0.0.0`, got `{s}`"))
    }
}

pub fn is_listen_host(raw: &str) -> bool {
    ListenHost::parse(raw).is_some()
}

pub fn parse_scheme_default_port(text: &str) -> Option<(Option<u16>, &str)> {
    let Some((scheme, rest)) = text.split_once("://") else {
        return Some((Some(443), text));
    };
    let bytes = scheme.as_bytes();
    let valid_start = bytes.first().is_some_and(u8::is_ascii_alphabetic);
    let valid_rest = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_start || !valid_rest {
        return None;
    }
    let def = if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("ws") {
        Some(80)
    } else if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") {
        Some(443)
    } else {
        None
    };
    Some((def, rest))
}

/// Normalizes a user-supplied host name to the canonical `Host` form matching upstream `hostNameOf`.
pub fn host_name_of(typed: &str) -> Option<String> {
    let text = typed.trim();
    if text.is_empty() || contains_forbidden_chars(text) {
        return None;
    }
    let (default_port, after_scheme) = parse_scheme_default_port(text)?;
    let cut = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..cut];
    if authority.is_empty() || authority.contains(['@', '[', ']', '\\']) {
        return None;
    }
    let (host, port) = parse_dns_authority(authority)?;
    let formatted = match port {
        Some(p) if Some(p) != default_port => format!("{host}:{p}"),
        _ => host,
    };
    (formatted.len() <= HOST_NAME_MAX_BYTES).then_some(formatted)
}

/// Returns true when `host` (without port) names loopback or unspecified `0.0.0.0`.
pub fn is_loopback_or_unspecified_host(host: &str) -> bool {
    let lower = host.to_ascii_lowercase();
    let bare = lower.strip_suffix('.').unwrap_or(&lower);
    if bare == "localhost" || bare.ends_with(".localhost") || bare == "[::1]" {
        return true;
    }
    bare.parse::<Ipv4Addr>()
        .is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// Normalizes a `--public-host` or `Public address` entry, rejecting loopback and `0.0.0.0` so
/// remote requests can never be promoted through a public host list.
pub fn public_host_of(typed: &str) -> Option<String> {
    let normalized = host_name_of(typed)?;
    let host_part = normalized.split(':').next().unwrap_or(&normalized);
    if is_loopback_or_unspecified_host(host_part) {
        return None;
    }
    Some(normalized)
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NormalizedAuthority {
    pub host: String,
    pub port: Option<u16>,
    pub is_loopback: bool,
}

impl NormalizedAuthority {
    /// Parses an HTTP `Host` header value once, rejecting schemes, paths, userinfo, control chars,
    /// invalid ports, and non-loopback IPv6 literals.
    pub fn parse_http_host(raw: &str) -> Option<Self> {
        if raw.is_empty()
            || raw.len() > HOST_NAME_MAX_BYTES
            || contains_forbidden_chars(raw)
            || raw.contains(['/', '?', '#', '@', '\\'])
        {
            return None;
        }
        if raw.starts_with('[') {
            return parse_loopback_ipv6_authority(raw);
        }
        if raw.contains(['[', ']']) {
            return None;
        }
        let (host, port) = parse_dns_authority(raw)?;
        let is_loopback = host == "localhost" || host.parse::<Ipv4Addr>() == Ok(Ipv4Addr::LOCALHOST);
        Some(Self {
            host,
            port,
            is_loopback,
        })
    }

    pub fn effective_port(&self, default_port: u16) -> u16 {
        self.port.unwrap_or(default_port)
    }

    /// Canonical public host form matching `host_name_of` (default `:443` stripped).
    pub fn canonical_public(&self) -> String {
        match self.port {
            Some(p) if p != 443 => format!("{}:{p}", self.host),
            _ => self.host.clone(),
        }
    }

    pub fn with_port_for_http(&self, default_port: u16) -> String {
        let port = self.effective_port(default_port);
        if port == 80 {
            self.host.clone()
        } else {
            format!("{}:{port}", self.host)
        }
    }

    pub fn from_host_headers(host_headers: &[String]) -> Result<Self, &'static str> {
        match host_headers {
            [] => Err("missing Host header"),
            [single] => Self::parse_http_host(single).ok_or("invalid Host authority"),
            _ => Err("duplicate Host header"),
        }
    }

    pub fn validate_forwarded_host(
        &self,
        forwarded_host: Option<&str>,
        verified_relay: bool,
    ) -> Result<(), &'static str> {
        let Some(raw) = forwarded_host else {
            return Ok(());
        };
        let Some(fwd) = Self::parse_http_host(raw) else {
            return Err("forged or invalid X-Forwarded-Host header");
        };
        if !verified_relay || fwd.is_loopback || fwd.canonical_public() != self.canonical_public() {
            return Err("forged X-Forwarded-Host header");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OriginScheme {
    Http,
    Https,
}

impl OriginScheme {
    pub const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NormalizedOrigin {
    pub scheme: OriginScheme,
    pub authority: NormalizedAuthority,
}

impl NormalizedOrigin {
    pub fn parse(raw: &str) -> Option<Self> {
        let text = raw.trim();
        if text.is_empty() || text.len() > HOST_NAME_MAX_BYTES + 16 || contains_forbidden_chars(text) {
            return None;
        }
        let (scheme_raw, rest) = text.split_once("://")?;
        let scheme = match scheme_raw.to_ascii_lowercase().as_str() {
            "http" => OriginScheme::Http,
            "https" => OriginScheme::Https,
            _ => return None,
        };
        let authority = NormalizedAuthority::parse_http_host(rest)?;
        Some(Self { scheme, authority })
    }

    pub fn effective_port(&self) -> u16 {
        self.authority.effective_port(self.scheme.default_port())
    }

    pub fn from_headers(origin_headers: &[String], fallback: Option<&str>) -> Result<Option<Self>, &'static str> {
        if origin_headers.len() > 1 {
            return Err("duplicate Origin header");
        }
        match origin_headers.first().map(String::as_str).or(fallback) {
            Some(raw) => Self::parse(raw).map(Some).ok_or("invalid Origin header"),
            None => Ok(None),
        }
    }

    pub fn matches_loopback(&self, host: &str, local_port: u16) -> bool {
        self.scheme == OriginScheme::Http && self.authority.host == host && self.effective_port() == local_port
    }

    pub fn matches_public(&self, canonical_host: &str) -> bool {
        self.scheme == OriginScheme::Https && self.authority.canonical_public() == canonical_host
    }
}

fn contains_forbidden_chars(text: &str) -> bool {
    text.bytes().any(|b| b <= 0x20 || b == 0x7f || !b.is_ascii())
}

fn parse_loopback_ipv6_authority(raw: &str) -> Option<NormalizedAuthority> {
    let rest = raw.strip_prefix('[')?;
    let close = rest.find(']')?;
    let addr = &rest[..close];
    let suffix = &rest[close + 1..];
    if !addr.eq_ignore_ascii_case("::1") {
        return None;
    }
    let port = if suffix.is_empty() {
        None
    } else {
        Some(parse_port_strict(suffix.strip_prefix(':')?)?)
    };
    Some(NormalizedAuthority {
        host: "[::1]".to_owned(),
        port,
        is_loopback: true,
    })
}

fn parse_dns_authority(authority: &str) -> Option<(String, Option<u16>)> {
    let (raw_host, port) = split_host_port(authority)?;
    let lower_host = raw_host.to_ascii_lowercase();
    let host = lower_host.strip_suffix('.').unwrap_or(&lower_host);
    if !is_valid_dns_or_ipv4_host(host) {
        return None;
    }
    Some((host.to_owned(), port))
}

fn split_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if let Some((host, raw_port)) = authority.split_once(':') {
        if raw_port.contains(':') {
            return None;
        }
        Some((host, Some(parse_port_strict(raw_port)?)))
    } else {
        Some((authority, None))
    }
}

fn parse_port_strict(raw_port: &str) -> Option<u16> {
    if raw_port.is_empty() || !raw_port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = raw_port.trim_start_matches('0');
    if trimmed.is_empty() {
        return None;
    }
    let port = trimmed.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

fn is_valid_dns_or_ipv4_host(host: &str) -> bool {
    if host.is_empty() || host.len() > HOST_NAME_MAX_BYTES {
        return false;
    }
    host.split('.').all(is_valid_dns_label)
}

fn is_valid_dns_label(label: &str) -> bool {
    let bytes = label.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let Some(&last) = bytes.last() else {
        return false;
    };
    is_alnum_lower(first) && is_alnum_lower(last) && bytes.iter().all(|&b| is_alnum_lower(b) || b == b'-')
}

fn is_alnum_lower(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}
