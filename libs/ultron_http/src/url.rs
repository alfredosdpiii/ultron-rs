//! The URL subset HTTP/1.1 clients need: scheme, host, port, target.

use crate::error::{HttpError, HttpResult};

/// `scheme://host[:port]/path[?query]` with defaults applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    /// Leading-slash path, or `/` when the URL had none.
    pub path: String,
    /// The query string including its `?`, or empty.
    pub query: String,
}

impl Url {
    /// Parses an absolute HTTP or HTTPS URL.
    pub fn parse(input: &str) -> HttpResult<Url> {
        let (scheme, rest) = input
            .split_once("://")
            .ok_or_else(|| HttpError::protocol("URL has no scheme"))?;
        if scheme != "http" && scheme != "https" {
            return Err(HttpError::protocol("URL is not HTTP or HTTPS"));
        }

        let (authority, tail) = match rest.find('/') {
            Some(slash) => (&rest[..slash], &rest[slash..]),
            None => (rest, "/"),
        };
        let authority = authority.split('@').next_back().unwrap_or(authority);

        let default_port = if scheme == "https" { 443 } else { 80 };
        let (host, port) = match authority.rsplit_once(':') {
            Some((host, port)) => (
                host.to_string(),
                port.parse::<u16>().map_err(|_| {
                    HttpError::protocol("URL port is not a number")
                })?,
            ),
            None => (authority.to_string(), default_port),
        };
        if host.is_empty() {
            return Err(HttpError::protocol("URL host is empty"));
        }

        let (path, query) = match tail.split_once('?') {
            Some((path, query)) => (path.to_string(), format!("?{query}")),
            None => (tail.to_string(), String::new()),
        };
        let path = remove_dot_segments(&path);

        Ok(Url {
            scheme: scheme.to_string(),
            host,
            port,
            path,
            query,
        })
    }

    pub fn is_tls(&self) -> bool {
        self.scheme == "https"
    }

    /// `Host` header value, with the port omitted when it is default.
    pub fn host_header(&self) -> String {
        let default_port = if self.is_tls() { 443 } else { 80 };
        if self.port == default_port {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// Request target for origin-form requests.
    pub fn path_and_query(&self) -> String {
        format!("{}{}", self.path, self.query)
    }

    /// The full URL as written, for absolute-form proxy requests.
    pub fn absolute(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host_header(), self.path_and_query())
    }
}

/// Resolves `.` and `..` path segments, per RFC 3986.
fn remove_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let ends_in_dot = path.ends_with("/.") || path.ends_with("/..");

    for segment in path.split('/') {
        match segment {
            "." => {}
            ".." if out.len() > 1 => drop(out.pop()),
            ".." => {}
            other => out.push(other),
        }
    }

    let mut joined = out.join("/");
    if ends_in_dot && !joined.ends_with('/') && joined != *path {
        joined.push('/');
    }

    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_and_port() {
        let url = Url::parse("http://example.com:8080/v1/chat?q=1").expect("parses");

        assert_eq!(url.host, "example.com");
        assert_eq!(url.port, 8080);
        assert_eq!(url.path_and_query(), "/v1/chat?q=1");
        assert!(!url.is_tls());
    }

    #[test]
    fn defaults_ports_and_path() {
        let plain = Url::parse("http://example.com").expect("parses");
        let secure = Url::parse("https://api.test").expect("parses");

        assert_eq!((plain.port, plain.path.as_str()), (80, "/"));
        assert_eq!((secure.port, secure.path.as_str()), (443, "/"));
        assert_eq!(secure.host_header(), "api.test");
        assert_eq!(plain.absolute(), "http://example.com/");
    }

    #[test]
    fn host_header_keeps_custom_port() {
        let url = Url::parse("https://example.com:8443/x").expect("parses");

        assert_eq!(url.host_header(), "example.com:8443");
    }

    #[test]
    fn rejects_bad_urls() {
        assert!(Url::parse("ftp://example.com").is_err());
        assert!(Url::parse("example.com/no-scheme").is_err());
        assert!(Url::parse("http://:80/").is_err());
        assert!(Url::parse("http://example.com:notaport/").is_err());
    }

    #[test]
    fn dot_segments_resolve() {
        assert_eq!(
            Url::parse("http://a.test/dir/../other?q").expect("parses").path,
            "/other"
        );
        assert_eq!(
            Url::parse("http://a.test/a/./b/").expect("parses").path,
            "/a/b/"
        );
        assert_eq!(Url::parse("http://a.test/../x").expect("parses").path, "/x");
    }

    #[test]
    fn userinfo_is_dropped() {
        let url = Url::parse("http://user:pass@example.com/p").expect("parses");

        assert_eq!(url.host, "example.com");
    }
}
