//! Methods, statuses, and the request and response records.

use crate::headers::HeaderMap;
use crate::url::Url;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
    Patch,
    Head,
    Options,
    Other(String),
}

impl Method {
    pub fn as_str(&self) -> &str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Patch => "PATCH",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
            Method::Other(name) => name,
        }
    }
}

/// A response status code with its standard reason phrase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Status(pub u16);

/// Standard reason phrases, in ascending code order.
const REASONS: &[(u16, &str)] = &[
    (200, "OK"),
    (201, "Created"),
    (202, "Accepted"),
    (204, "No Content"),
    (206, "Partial Content"),
    (301, "Moved Permanently"),
    (302, "Found"),
    (304, "Not Modified"),
    (307, "Temporary Redirect"),
    (308, "Permanent Redirect"),
    (400, "Bad Request"),
    (401, "Unauthorized"),
    (403, "Forbidden"),
    (404, "Not Found"),
    (405, "Method Not Allowed"),
    (408, "Request Timeout"),
    (409, "Conflict"),
    (413, "Payload Too Large"),
    (429, "Too Many Requests"),
    (500, "Internal Server Error"),
    (502, "Bad Gateway"),
    (503, "Service Unavailable"),
    (504, "Gateway Timeout"),
];

impl Status {
    pub fn reason(&self) -> &'static str {
        REASONS
            .iter()
            .find(|(code, _)| *code == self.0)
            .map(|(_, phrase)| *phrase)
            .unwrap_or("Unknown")
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.0)
    }

    pub fn is_redirect(&self) -> bool {
        (300..400).contains(&self.0)
    }

    /// 1xx, 204, and 304 responses never carry a body.
    pub fn forbids_body(&self) -> bool {
        (100..200).contains(&self.0) || self.0 == 204 || self.0 == 304
    }
}

/// The protocol line, kept explicit so parsing can reject surprises.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Version {
    Http10,
    Http11,
}

impl Version {
    pub fn as_str(&self) -> &'static str {
        match self {
            Version::Http10 => "HTTP/1.0",
            Version::Http11 => "HTTP/1.1",
        }
    }
}

/// A request the client is about to send.
#[derive(Clone, Debug)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Request {
    pub fn get(url: &str) -> crate::error::HttpResult<Request> {
        Request::build(Method::Get, url, Vec::new())
    }

    pub fn post(url: &str, body: Vec<u8>) -> crate::error::HttpResult<Request> {
        Request::build(Method::Post, url, body)
    }

    pub fn build(
        method: Method,
        url: &str,
        body: Vec<u8>,
    ) -> crate::error::HttpResult<Request> {
        let url = Url::parse(url)?;

        let mut headers = HeaderMap::new();
        headers.insert("Host", &url.host_header());
        headers.insert("Accept", "*/*");
        headers.insert("Connection", "close");
        if !body.is_empty() {
            headers.insert("Content-Length", &body.len().to_string());
        }

        Ok(Request {
            method,
            url,
            headers,
            body,
        })
    }
}

/// A fully buffered response.
#[derive(Clone, Debug)]
pub struct Response {
    pub version: Version,
    pub status: Status,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Response {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_carry_reasons() {
        assert_eq!(Status(200).reason(), "OK");
        assert_eq!(Status(429).reason(), "Too Many Requests");
        assert_eq!(Status(599).reason(), "Unknown");
    }

    #[test]
    fn bodyless_statuses_are_known() {
        assert!(Status(204).forbids_body());
        assert!(Status(304).forbids_body());
        assert!(Status(100).forbids_body());
        assert!(!Status(200).forbids_body());
        assert!(!Status(404).forbids_body());
    }

    #[test]
    fn redirects_and_success_classify() {
        assert!(Status(302).is_redirect());
        assert!(!Status(503).is_success());
        assert!(Status(204).is_success());
    }

    #[test]
    fn requests_carry_defaults() {
        let request = Request::post("http://example.com/echo", b"hi".to_vec())
            .expect("builds");

        assert_eq!(request.method.as_str(), "POST");
        assert_eq!(request.headers.get("host"), Some("example.com"));
        assert_eq!(request.headers.get("content-length"), Some("2"));
        assert_eq!(request.headers.get("connection"), Some("close"));
    }
}
