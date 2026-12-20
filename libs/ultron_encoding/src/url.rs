//! RFC 3986 / WHATWG subset URL parser, resolver, and `file://` path conversion.

use std::fmt;
use std::path::{Path, PathBuf};

/// Errors returned by [`Url::parse`] and [`Url::join`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UrlError {
    MissingScheme,
    InvalidScheme,
    EmptyHost,
    InvalidPort,
    InvalidIpv6Host,
    NonFileScheme,
    RelativeFilePath,
}

impl fmt::Display for UrlError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingScheme => write!(formatter, "URL is missing a scheme"),
            Self::InvalidScheme => write!(formatter, "URL scheme contains invalid characters"),
            Self::EmptyHost => write!(formatter, "URL authority is missing a host"),
            Self::InvalidPort => write!(formatter, "URL port is invalid"),
            Self::InvalidIpv6Host => write!(formatter, "URL IPv6 host literal is unclosed"),
            Self::NonFileScheme => write!(formatter, "URL does not use the file:// scheme"),
            Self::RelativeFilePath => write!(formatter, "file URL requires an absolute path"),
        }
    }
}

impl std::error::Error for UrlError {}

/// Parsed URL with explicit components and normalized lowercase scheme and host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    scheme: String,
    has_authority: bool,
    username: String,
    password: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    path: String,
    query: Option<String>,
    fragment: Option<String>,
}

impl Url {
    /// Parses an absolute URL string.
    pub fn parse(input: &str) -> Result<Self, UrlError> {
        let trimmed = input.trim();
        let (raw_scheme, rest) = trimmed.split_once(':').ok_or(UrlError::MissingScheme)?;

        if !is_valid_scheme(raw_scheme) {
            return Err(UrlError::InvalidScheme);
        }
        let scheme = raw_scheme.to_ascii_lowercase();

        let (before_fragment, fragment) = split_optional(rest, '#');
        let (before_query, query) = split_optional(before_fragment, '?');

        if let Some(after_slashes) = before_query.strip_prefix("//") {
            let (raw_authority, raw_path) = split_authority_and_path(after_slashes);
            let parsed = parse_authority(raw_authority, &scheme)?;
            let path = if raw_path.is_empty() && requires_root_slash(&scheme) {
                "/".to_string()
            } else {
                raw_path.to_string()
            };

            return Ok(Self {
                scheme,
                has_authority: true,
                username: parsed.username,
                password: parsed.password,
                host: parsed.host,
                port: parsed.port,
                path,
                query: query.map(str::to_string),
                fragment: fragment.map(str::to_string),
            });
        }

        Ok(Self {
            scheme,
            has_authority: false,
            username: String::new(),
            password: None,
            host: None,
            port: None,
            path: before_query.to_string(),
            query: query.map(str::to_string),
            fragment: fragment.map(str::to_string),
        })
    }

    /// Resolves `reference` against `self` per RFC 3986 section 5.2.
    pub fn join(&self, reference: &str) -> Result<Self, UrlError> {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return Ok(self.clone());
        }

        if has_scheme_prefix(trimmed) {
            return Self::parse(trimmed);
        }

        if trimmed.starts_with("//") {
            return Self::parse(&format!("{}:{trimmed}", self.scheme));
        }

        let (before_fragment, fragment) = split_optional(trimmed, '#');
        let (raw_path, query) = split_optional(before_fragment, '?');

        let mut joined = self.clone();
        joined.fragment = fragment.map(str::to_string);

        if raw_path.is_empty() {
            if query.is_some() {
                joined.query = query.map(str::to_string);
            }
            return Ok(joined);
        }

        let merged_path = if raw_path.starts_with('/') {
            remove_dot_segments(raw_path)
        } else {
            let base_dir = merge_base_directory(&self.path);
            remove_dot_segments(&format!("{base_dir}{raw_path}"))
        };

        joined.path = merged_path;
        joined.query = query.map(str::to_string);
        Ok(joined)
    }

    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }

    pub fn host_str(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub fn port(&self) -> Option<u16> {
        self.port
    }

    pub fn default_port(&self) -> Option<u16> {
        scheme_default_port(&self.scheme)
    }

    pub fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| self.default_port())
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    pub fn fragment(&self) -> Option<&str> {
        self.fragment.as_deref()
    }

    pub fn query_pairs(&self) -> Vec<(String, String)> {
        match &self.query {
            Some(query) => crate::uri::parse_query_pairs(query),
            None => Vec::new(),
        }
    }

    /// Returns `<scheme>://<host>[:<port>]` when the URL has a host, or `"null"` otherwise.
    pub fn origin(&self) -> String {
        let Some(host) = &self.host else {
            return "null".to_string();
        };
        let omit_port = self.port.is_none() || self.port == self.default_port();
        if omit_port {
            format!("{}://{host}", self.scheme)
        } else {
            format!("{}://{host}:{}", self.scheme, self.port.unwrap_or(0))
        }
    }

    pub fn set_query(&mut self, query: Option<&str>) {
        self.query = query.map(str::to_string);
    }

    pub fn set_fragment(&mut self, fragment: Option<&str>) {
        self.fragment = fragment.map(str::to_string);
    }
}

impl Url {
    fn fmt_authority(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("//")?;

        if !self.username.is_empty() || self.password.is_some() {
            formatter.write_str(&self.username)?;
            if let Some(password) = &self.password {
                write!(formatter, ":{password}")?;
            }
            formatter.write_str("@")?;
        }

        if let Some(host) = &self.host {
            formatter.write_str(host)?;
        }
        if let Some(port) = self.port {
            write!(formatter, ":{port}")?;
        }
        Ok(())
    }
}

impl fmt::Display for Url {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:", self.scheme)?;

        if self.has_authority {
            self.fmt_authority(formatter)?;
        }

        formatter.write_str(&self.path)?;
        if let Some(query) = &self.query {
            write!(formatter, "?{query}")?;
        }
        if let Some(fragment) = &self.fragment {
            write!(formatter, "#{fragment}")?;
        }
        Ok(())
    }
}

struct ParsedAuthority {
    username: String,
    password: Option<String>,
    host: Option<String>,
    port: Option<u16>,
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn has_scheme_prefix(text: &str) -> bool {
    let Some((candidate, _)) = text.split_once(':') else {
        return false;
    };
    is_valid_scheme(candidate)
}

fn split_optional(text: &str, delimiter: char) -> (&str, Option<&str>) {
    match text.split_once(delimiter) {
        Some((head, tail)) => (head, Some(tail)),
        None => (text, None),
    }
}

fn split_authority_and_path(text: &str) -> (&str, &str) {
    match text.find('/') {
        Some(slash_index) => (&text[..slash_index], &text[slash_index..]),
        None => (text, ""),
    }
}

fn scheme_default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" | "ws" => Some(80),
        "https" | "wss" => Some(443),
        "ftp" => Some(21),
        _ => None,
    }
}

fn requires_root_slash(scheme: &str) -> bool {
    matches!(scheme, "http" | "https" | "ws" | "wss" | "ftp")
}

fn parse_authority(raw: &str, scheme: &str) -> Result<ParsedAuthority, UrlError> {
    if raw.is_empty() {
        if scheme == "file" {
            return Ok(ParsedAuthority {
                username: String::new(),
                password: None,
                host: None,
                port: None,
            });
        }
        return Err(UrlError::EmptyHost);
    }

    let (userinfo, host_port) = match raw.rsplit_once('@') {
        Some((info, rest)) => (Some(info), rest),
        None => (None, raw),
    };

    let (username, password) = match userinfo {
        Some(info) => match info.split_once(':') {
            Some((user, pass)) => (user.to_string(), Some(pass.to_string())),
            None => (info.to_string(), None),
        },
        None => (String::new(), None),
    };

    let (host, port) = parse_host_and_port(host_port)?;
    Ok(ParsedAuthority {
        username,
        password,
        host: Some(host),
        port,
    })
}

fn parse_host_and_port(host_port: &str) -> Result<(String, Option<u16>), UrlError> {
    if host_port.starts_with('[') {
        let close = host_port.find(']').ok_or(UrlError::InvalidIpv6Host)?;
        let host = host_port[..=close].to_ascii_lowercase();
        let remainder = &host_port[close + 1..];
        let port = parse_optional_port(remainder)?;
        return Ok((host, port));
    }

    let (raw_host, port_suffix) = match host_port.rsplit_once(':') {
        Some((host, port_digits)) => (host, Some(port_digits)),
        None => (host_port, None),
    };

    if raw_host.is_empty() {
        return Err(UrlError::EmptyHost);
    }

    let port = match port_suffix {
        None | Some("") => None,
        Some(digits) => Some(digits.parse::<u16>().map_err(|_| UrlError::InvalidPort)?),
    };

    Ok((raw_host.to_ascii_lowercase(), port))
}

fn parse_optional_port(remainder: &str) -> Result<Option<u16>, UrlError> {
    if remainder.is_empty() {
        return Ok(None);
    }
    let Some(digits) = remainder.strip_prefix(':') else {
        return Err(UrlError::InvalidPort);
    };
    if digits.is_empty() {
        return Ok(None);
    }
    digits
        .parse::<u16>()
        .map(Some)
        .map_err(|_| UrlError::InvalidPort)
}

fn merge_base_directory(base_path: &str) -> String {
    match base_path.rfind('/') {
        Some(index) => base_path[..=index].to_string(),
        None => "/".to_string(),
    }
}

fn remove_dot_segments(path: &str) -> String {
    let leading_slash = path.starts_with('/');
    let trailing_slash = path.ends_with('/') || path.ends_with("/.") || path.ends_with("/..");
    let mut stack: Vec<&str> = Vec::new();

    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            normal => stack.push(normal),
        }
    }

    let mut output = String::new();
    if leading_slash {
        output.push('/');
    }
    output.push_str(&stack.join("/"));
    if trailing_slash && !output.ends_with('/') {
        output.push('/');
    }
    output
}

/// Converts a `file://` URL to a local filesystem path, percent-decoding path bytes.
pub fn file_url_to_path(url: &Url) -> Result<PathBuf, UrlError> {
    if url.scheme() != "file" {
        return Err(UrlError::NonFileScheme);
    }
    let decoded = crate::uri::decode(url.path());
    Ok(PathBuf::from(decoded))
}

/// Converts an absolute POSIX path into a `file://` URL with percent-encoded special characters.
pub fn path_to_file_url(path: &Path) -> Result<Url, UrlError> {
    if !path.is_absolute() {
        return Err(UrlError::RelativeFilePath);
    }

    let raw = path.to_string_lossy();
    let mut encoded_path = String::with_capacity(raw.len());

    for segment in raw.split('/') {
        if !encoded_path.is_empty() || raw.starts_with('/') {
            if !segment.is_empty() {
                encoded_path.push('/');
            }
        }
        if !segment.is_empty() {
            encoded_path.push_str(&crate::uri::encode_component(segment));
        }
    }

    if encoded_path.is_empty() {
        encoded_path.push('/');
    }

    Url::parse(&format!("file://{encoded_path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv6_and_query() {
        let parsed = Url::parse("HTTPS://alice:sec%20ret@[::1]:8443/v1/chat?model=opus&stream=true#top")
            .unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.username(), "alice");
        assert_eq!(parsed.password(), Some("sec%20ret"));
        assert_eq!(parsed.host_str(), Some("[::1]"));
        assert_eq!(parsed.port(), Some(8443));
        assert_eq!(parsed.effective_port(), Some(8443));
        assert_eq!(parsed.origin(), "https://[::1]:8443");
        assert_eq!(parsed.path(), "/v1/chat");
        assert_eq!(parsed.fragment(), Some("top"));
        assert_eq!(
            parsed.query_pairs(),
            vec![
                ("model".to_string(), "opus".to_string()),
                ("stream".to_string(), "true".to_string()),
            ]
        );
        assert_eq!(
            parsed.to_string(),
            "https://alice:sec%20ret@[::1]:8443/v1/chat?model=opus&stream=true#top"
        );
    }

    #[test]
    fn joins_relative_paths() {
        let base = Url::parse("https://api.example.com/v1/agents/run?old=1").unwrap();
        assert_eq!(
            base.join("../sessions/list?limit=10").unwrap().to_string(),
            "https://api.example.com/v1/sessions/list?limit=10"
        );
        assert_eq!(
            base.join("/health").unwrap().to_string(),
            "https://api.example.com/health"
        );
        assert_eq!(
            base.join("?fresh=2#done").unwrap().to_string(),
            "https://api.example.com/v1/agents/run?fresh=2#done"
        );
    }

    #[test]
    fn file_url_conversions_round_trip() {
        let original = Path::new("/tmp/my project/file #1.txt");
        let url = path_to_file_url(original).unwrap();
        assert_eq!(url.to_string(), "file:///tmp/my%20project/file%20%231.txt");
        assert_eq!(file_url_to_path(&url).unwrap(), original);
        assert_eq!(path_to_file_url(Path::new("relative/path")), Err(UrlError::RelativeFilePath));
    }
}
