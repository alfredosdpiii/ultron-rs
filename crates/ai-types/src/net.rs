//! How HTTP clients reach the network, matching undici's `EnvHttpProxyAgent`:
//! `http_proxy`/`HTTP_PROXY` for `http:` URLs, `https_proxy`/`HTTPS_PROXY` (else the HTTP proxy)
//! for `https:` URLs, and `no_proxy`/`NO_PROXY` exceptions.
//!
//! Proxy variables come from an injected lookup when present, never from this process's own
//! environment unless `ClientConfig::proxy` is `None`.

use crate::env::{ProviderEnv, provider_env_value};
use ultron_json::to_json_string;

/// Parsed URL components needed for proxy routing (supports IPv6 bracketed hosts and arbitrary
/// schemes).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
}

impl ParsedUrl {
    pub fn parse(input: &str) -> Option<Self> {
        let (scheme_raw, rest) = input.split_once("://")?;
        if scheme_raw.is_empty()
            || !scheme_raw
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        {
            return None;
        }
        let scheme = scheme_raw.to_ascii_lowercase();

        let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, tail)| tail);
        if host_port.is_empty() {
            return None;
        }

        let (host, port) = parse_host_and_port(host_port)?;
        if host.is_empty() {
            return None;
        }

        Some(ParsedUrl { scheme, host, port })
    }
}

fn parse_host_and_port(authority: &str) -> Option<(String, Option<u16>)> {
    if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let host = format!("[{}]", &after_open[..close]);
        let rest = &after_open[close + 1..];
        if rest.is_empty() {
            return Some((host, None));
        }
        let port_str = rest.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }

    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if port_str.is_empty() {
            return Some((host.to_string(), None));
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host.to_string(), Some(port)));
    }

    Some((authority.to_string(), None))
}

/// The proxy variables of one environment (`EnvHttpProxyAgent`'s constructor and `#parseNoProxy`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxyEnv {
    /// `http_proxy ?? HTTP_PROXY`, when set to a non-empty value.
    pub http: Option<String>,
    /// `https_proxy ?? HTTPS_PROXY`, when set to a non-empty value (unset: `http:`'s proxy
    /// serves `https:` too).
    pub https: Option<String>,
    /// `no_proxy ?? NO_PROXY ?? ""`.
    pub no_proxy: String,
}

/// One `NO_PROXY` entry: a host name (lower case, no leading `*.`/`.`, no trailing `.`) and a
/// port (0: any).
#[derive(Clone, Debug, PartialEq, Eq)]
struct NoProxyEntry {
    hostname: String,
    port: u16,
}

impl ProxyEnv {
    /// The proxy variables `var` holds. JavaScript's `??` keeps an empty lowercase variable over
    /// its uppercase form, and an empty value means no proxy.
    pub fn from_lookup(var: &dyn Fn(&str) -> Option<String>) -> ProxyEnv {
        let pick = |lower: &str, upper: &str| {
            var(lower)
                .or_else(|| var(upper))
                .filter(|value| !value.is_empty())
        };
        ProxyEnv {
            http: pick("http_proxy", "HTTP_PROXY"),
            https: pick("https_proxy", "HTTPS_PROXY"),
            no_proxy: var("no_proxy")
                .or_else(|| var("NO_PROXY"))
                .unwrap_or_default(),
        }
    }

    /// Reads proxy variables from the current process environment.
    pub fn from_process_env() -> ProxyEnv {
        ProxyEnv::from_lookup(&|name| std::env::var(name).ok())
    }

    pub fn is_set(&self) -> bool {
        self.http.is_some() || self.https.is_some()
    }

    fn entries(&self) -> Vec<NoProxyEntry> {
        self.no_proxy
            .split([',', ' ', '\t', '\n', '\r', '\u{b}', '\u{c}'])
            .filter(|entry| !entry.is_empty())
            .map(parse_no_proxy_entry)
            .collect()
    }

    fn should_proxy(&self, hostname: &str, port: u16) -> bool {
        let entries = self.entries();
        if entries.is_empty() {
            return true;
        }
        if self.no_proxy == "*" {
            return false;
        }
        !entries.iter().any(|entry| {
            (entry.port == 0 || entry.port == port)
                && (hostname == entry.hostname
                    || hostname.ends_with(&format!(".{}", entry.hostname)))
        })
    }

    /// The proxy a request to `url` goes through (`#getProxyAgentForUrl`), or `None` for a direct
    /// connection.
    pub fn proxy_for(&self, url: &ParsedUrl) -> Option<&str> {
        let https = url.scheme == "https";
        let mut hostname = strip_brackets(&url.host).to_lowercase();
        if hostname.len() > 1 && hostname.ends_with('.') {
            hostname.pop();
        }
        let default_port = match url.scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => 0,
        };
        let port = url.port.unwrap_or(default_port);
        if !self.should_proxy(&hostname, port) {
            return None;
        }
        let http = self.http.as_deref();
        if https {
            self.https.as_deref().or(http)
        } else {
            http
        }
    }

    /// Convenience wrapper parsing `url` before routing.
    pub fn proxy_for_str(&self, url: &str) -> Option<&str> {
        let parsed = ParsedUrl::parse(url)?;
        self.proxy_for(&parsed)
    }
}

fn parse_no_proxy_entry(entry: &str) -> NoProxyEntry {
    let bracketed_with_port = entry.strip_prefix('[').and_then(|rest| {
        let (host, port) = rest.split_once("]:")?;
        let port = digits(port)?;
        (!host.is_empty()).then(|| (host.to_string(), port))
    });

    let (hostname, port) = bracketed_with_port.unwrap_or_else(|| {
        let unbracketed = entry
            .strip_prefix('[')
            .and_then(|trimmed| trimmed.strip_suffix(']'))
            .filter(|trimmed| !trimmed.is_empty())
            .unwrap_or(entry);
        let split = (unbracketed.matches(':').count() == 1)
            .then(|| unbracketed.rsplit_once(':'))
            .flatten()
            .filter(|(host, _)| !host.is_empty())
            .and_then(|(host, port)| digits(port).map(|parsed| (host.to_string(), parsed)));
        split.unwrap_or_else(|| (unbracketed.to_string(), 0))
    });

    NoProxyEntry {
        hostname: normalize_entry_host(&hostname),
        port,
    }
}

fn digits(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(
        text.parse::<u32>()
            .ok()
            .and_then(|parsed| u16::try_from(parsed).ok())
            .unwrap_or(u16::MAX),
    )
}

fn normalize_entry_host(hostname: &str) -> String {
    let stripped = hostname
        .strip_prefix("*.")
        .or_else(|| hostname.strip_prefix('.'))
        .unwrap_or(hostname);
    let stripped = match stripped.strip_suffix('.') {
        Some(head) if !head.is_empty() => head,
        _ => stripped,
    };
    stripped.to_lowercase()
}

/// How an HTTP client is built: its proxies, and extra trusted roots.
#[derive(Clone, Debug, Default)]
pub struct ClientConfig {
    /// `Some`: exactly these proxy variables (and nothing from this process's environment).
    /// `None`: reads this process's own environment.
    pub proxy: Option<ProxyEnv>,
    /// Certificates (PEM) trusted besides the system's: a test's TLS fake.
    pub extra_roots: Vec<Vec<u8>>,
}

impl ClientConfig {
    /// The configuration of a run whose environment is `var`.
    pub fn from_lookup(var: &dyn Fn(&str) -> Option<String>) -> ClientConfig {
        ClientConfig {
            proxy: Some(ProxyEnv::from_lookup(var)),
            extra_roots: Vec::new(),
        }
    }

    /// Resolves the proxy URL for `target`, honoring `self.proxy` (or the process environment
    /// when `self.proxy` is `None`).
    pub fn proxy_url_for(&self, target: &str) -> Option<String> {
        let env = match &self.proxy {
            Some(proxy) => proxy.clone(),
            None => ProxyEnv::from_process_env(),
        };
        if !env.is_set() {
            return None;
        }
        env.proxy_for_str(target).map(normalize_proxy_url)
    }
}

/// A proxy URI with default `http://` scheme when none was written.
pub fn normalize_proxy_url(uri: &str) -> String {
    if uri.contains("://") {
        uri.to_string()
    } else {
        format!("http://{uri}")
    }
}

pub const UNSUPPORTED_PROXY_PROTOCOL_MESSAGE: &str = concat!(
    "Unsupported proxy protocol. SOCKS and PAC proxy URLs are not supported; ",
    "use an HTTP or HTTPS proxy URL.",
);

fn node_proxy_env(key: &str, env: Option<&ProviderEnv>) -> String {
    let (lower, upper) = (key.to_lowercase(), key.to_uppercase());
    let from = |name: &str| {
        env.and_then(|map| map.get(name))
            .filter(|value| !value.is_empty())
            .cloned()
    };
    from(&lower)
        .or_else(|| from(&upper))
        .or_else(|| provider_env_value(&lower, None))
        .or_else(|| provider_env_value(&upper, None))
        .unwrap_or_default()
}

fn strip_brackets(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
}

fn parse_int(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn node_no_proxy_entry(entry: &str) -> Option<(String, u32)> {
    let trimmed = entry.trim().to_lowercase();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('[')
        && let Some(close) = trimmed.find(']')
    {
        let host = trimmed[1..close].to_string();
        let rest = &trimmed[close + 1..];
        return Some(match rest.strip_prefix(':') {
            Some(port) => (host, parse_int(port).unwrap_or(0)),
            None => (host, 0),
        });
    }
    if trimmed.split(':').count() > 2 {
        return Some((trimmed, 0));
    }
    if let Some(colon) = trimmed.rfind(':')
        && Some(colon) == trimmed.find(':')
        && let Some(port) = parse_int(&trimmed[colon + 1..])
    {
        return Some((trimmed[..colon].to_string(), port));
    }
    Some((trimmed, 0))
}

fn node_should_proxy(hostname: &str, port: u32, env: Option<&ProviderEnv>) -> bool {
    let no_proxy = node_proxy_env("no_proxy", env).to_lowercase();
    if no_proxy.is_empty() {
        return true;
    }
    if no_proxy == "*" {
        return false;
    }
    let target = hostname.to_lowercase();
    let target = strip_brackets(&target);

    no_proxy
        .split([',', ' ', '\t', '\n', '\r', '\u{b}', '\u{c}'])
        .all(|entry| {
            let Some((host, entry_port)) = node_no_proxy_entry(entry) else {
                return true;
            };
            if entry_port != 0 && entry_port != port {
                return true;
            }
            let mut domain = strip_brackets(&host);
            if let Some(rest) = domain.strip_prefix("*.") {
                domain = rest;
            } else if let Some(rest) = domain
                .strip_prefix('.')
                .or_else(|| domain.strip_prefix('*'))
            {
                domain = rest;
            }
            domain.is_empty() || (target != domain && !target.ends_with(&format!(".{domain}")))
        })
}

fn default_port_for_scheme(scheme: &str) -> u32 {
    match scheme {
        "ftp" => 21,
        "gopher" => 70,
        "http" | "ws" => 80,
        "https" | "wss" => 443,
        _ => 0,
    }
}

fn resolve_proxy_env_value(protocol: &str, env: Option<&ProviderEnv>) -> Option<String> {
    let mut proxy = node_proxy_env(&format!("{protocol}_proxy"), env);
    if proxy.is_empty() {
        proxy = node_proxy_env("all_proxy", env);
    }
    if proxy.is_empty() {
        return None;
    }
    if !proxy.contains("://") {
        proxy = format!("{protocol}://{proxy}");
    }
    Some(proxy)
}

fn validate_proxy_url(proxy: &str) -> Result<(), String> {
    let parsed = ParsedUrl::parse(proxy).ok_or_else(|| {
        format!("Invalid proxy URL {}: Invalid URL", to_json_string(&proxy))
    })?;
    if parsed.scheme != "http" && parsed.scheme != "https" {
        return Err(format!(
            "{UNSUPPORTED_PROXY_PROTOCOL_MESSAGE} Got {}:",
            parsed.scheme
        ));
    }
    Ok(())
}

/// `resolveHttpProxyUrlForTarget`: the HTTP(S) proxy URL `target` goes through under `env` (then
/// the process environment), `{protocol}_proxy` before `all_proxy`; `None` for a direct
/// connection; an error for a proxy URL that does not parse or is not HTTP(S).
pub fn node_proxy_for_target(
    target: &str,
    env: Option<&ProviderEnv>,
) -> Result<Option<String>, String> {
    let Some(url) = ParsedUrl::parse(target) else {
        return Ok(None);
    };
    if url.host.is_empty() {
        return Ok(None);
    }

    let port = url
        .port
        .map_or(default_port_for_scheme(&url.scheme), u32::from);
    if !node_should_proxy(strip_brackets(&url.host), port, env) {
        return Ok(None);
    }
    let Some(proxy) = resolve_proxy_env_value(&url.scheme, env) else {
        return Ok(None);
    };
    validate_proxy_url(&proxy)?;
    Ok(Some(proxy))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proxy_from(vars: &[(&str, &str)]) -> ProxyEnv {
        let pairs: Vec<(String, String)> = vars
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();
        ProxyEnv::from_lookup(&move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        })
    }

    #[test]
    fn lowercase_proxy_vars_win() {
        let proxy = proxy_from(&[("http_proxy", ""), ("HTTP_PROXY", "http://upper:1")]);
        assert_eq!(proxy.http, None);

        let proxy = proxy_from(&[
            ("https_proxy", "http://lower:2"),
            ("HTTPS_PROXY", "http://upper:3"),
        ]);
        assert_eq!(proxy.https.as_deref(), Some("http://lower:2"));
    }

    #[test]
    fn parsed_url_handles_ipv6_and_ports() {
        let url = ParsedUrl::parse("http://[::1]:9000/path").expect("ipv6 parses");
        assert_eq!(url.scheme, "http");
        assert_eq!(url.host, "[::1]");
        assert_eq!(url.port, Some(9000));
    }
}
