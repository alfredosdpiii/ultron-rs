//! HTTP/1.1 wire format: request serialization and response parsing.

use crate::error::{HttpError, HttpResult};
use crate::headers::HeaderMap;
use crate::types::{Request, Response, Status, Version};

/// Default ceiling on a single buffered response.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Serializes `request` for a direct origin server.
pub fn write_request(request: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    append_request_line(
        &mut out,
        request.method.as_str(),
        &request.url.path_and_query(),
    );
    append_headers(&mut out, &request.headers);
    out.extend_from_slice(&request.body);

    out
}

/// Serializes `request` in absolute form for a forward proxy.
pub fn write_proxy_request(request: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    append_request_line(&mut out, request.method.as_str(), &request.url.absolute());
    append_headers(&mut out, &request.headers);
    out.extend_from_slice(&request.body);

    out
}

/// Serializes a CONNECT request that opens a tunnel through a proxy.
pub fn write_connect_request(host: &str, port: u16) -> Vec<u8> {
    let mut out = Vec::new();
    append_request_line(&mut out, "CONNECT", &format!("{host}:{port}"));

    let mut headers = HeaderMap::new();
    headers.insert("Host", &format!("{host}:{port}"));
    headers.insert("Proxy-Connection", "keep-alive");
    append_headers(&mut out, &headers);

    out
}

fn append_request_line(out: &mut Vec<u8>, method: &str, target: &str) {
    out.extend_from_slice(method.as_bytes());
    out.push(b' ');
    out.extend_from_slice(target.as_bytes());
    out.extend_from_slice(b" HTTP/1.1\r\n");
}

fn append_headers(out: &mut Vec<u8>, headers: &HeaderMap) {
    for (name, value) in headers.iter() {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        if value.is_ascii() {
            out.extend_from_slice(value.as_bytes());
        } else if value.chars().all(|ch| (ch as u32) <= 0xff) {
            out.extend(value.chars().map(|ch| ch as u8));
        } else {
            out.extend_from_slice(value.as_bytes());
        }
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
}

/// Parses a header block terminated by a blank line.
///
/// Returns the block and the bytes that followed it, or `None` when the
/// block has not fully arrived yet.
pub fn take_header_block(buffer: &[u8]) -> Option<(&[u8], &[u8])> {
    find_double_newline(buffer).map(|cut| (&buffer[..cut.0], &buffer[cut.1..]))
}

/// Parses a complete head block into its parts.
pub fn parse_head(
    block: &[u8],
) -> HttpResult<(Version, Status, HeaderMap)> {
    let text = std::str::from_utf8(block)
        .map_err(|_| HttpError::protocol("headers are not UTF-8"))?;
    let mut lines = text.split('\n');

    let status_line = lines
        .next()
        .ok_or_else(|| HttpError::protocol("empty response"))?
        .trim_end_matches('\r');

    let version = if status_line.starts_with("HTTP/1.1 ") {
        Version::Http11
    } else if status_line.starts_with("HTTP/1.0 ") {
        Version::Http10
    } else {
        return Err(HttpError::protocol("unrecognized status line"));
    };

    let code = status_line
        .split(' ')
        .nth(1)
        .ok_or_else(|| HttpError::protocol("status line has no code"))?
        .parse::<u16>()
        .map_err(|_| HttpError::protocol("status code is not a number"))?;

    let headers = parse_headers(lines)?;

    Ok((version, Status(code), headers))
}

/// Whether this head describes a body that ends only at EOF.
pub fn body_ends_at_close(status: Status, headers: &HeaderMap) -> bool {
    let chunked = headers
        .get("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"));

    !status.forbids_body() && !chunked && headers.get("content-length").is_none()
}

/// Locates `\r\n\r\n` or a bare `\n\n` terminator.
fn find_double_newline(buffer: &[u8]) -> Option<(usize, usize)> {
    let crlf = find_subslice(buffer, b"\r\n\r\n");
    let bare = find_subslice(buffer, b"\n\n");

    match (crlf, bare) {
        (Some(a), Some(b)) => Some(if a < b { (a, a + 4) } else { (b, b + 2) }),
        (Some(a), None) => Some((a, a + 4)),
        (None, Some(b)) => Some((b, b + 2)),
        (None, None) => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.len() > haystack.len() {
        return None;
    }

    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Incremental response reader: feed it socket bytes, take complete
/// responses out.
#[derive(Debug)]
pub struct ResponseParser {
    buffer: Vec<u8>,
    /// A HEAD response has headers but never a body.
    head_only: bool,
    max_bytes: usize,
}

#[derive(Debug, Eq, PartialEq)]
enum BodyKind {
    Length(usize),
    Chunked,
    UntilClose,
    None,
}

impl ResponseParser {
    pub fn new(head_only: bool, max_bytes: usize) -> ResponseParser {
        ResponseParser {
            buffer: Vec::new(),
            head_only,
            max_bytes,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buffer.extend_from_slice(bytes);
    }

    /// Bytes held while waiting for the response to complete.
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    /// The response size ceiling this parser enforces.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// True once a head arrived that only ends its body at EOF.
    ///
    /// Before the head lands this is false: the body kind is unknown.
    pub fn until_close_needed(&self) -> bool {
        let Some((block, _)) = take_header_block(&self.buffer) else {
            return false;
        };

        let Ok((_, status, headers)) = parse_head(block) else {
            return false;
        };
        if self.head_only || status.forbids_body() {
            return false;
        }

        matches!(
            parse_body_kind(&headers, self.max_bytes),
            Ok(BodyKind::UntilClose)
        )
    }

    /// Attempts to complete one response; `Ok(None)` means more bytes
    /// are needed.
    pub fn poll(&mut self) -> HttpResult<Option<Response>> {
        let Some((block_end, body_start)) = find_double_newline(&self.buffer) else {
            return Ok(None);
        };

        let block = self.buffer[..block_end].to_vec();
        let (version, status, headers) = parse_head(&block)?;
        let kind = if self.head_only || status.forbids_body() {
            BodyKind::None
        } else {
            parse_body_kind(&headers, self.max_bytes)?
        };

        let (consumed, body) = match kind {
            BodyKind::None => (body_start, Vec::new()),
            BodyKind::Length(length) => {
                let available = self.buffer.len() - body_start;
                if available < length {
                    return Ok(None);
                }

                let body = self.buffer[body_start..body_start + length].to_vec();
                (body_start + length, body)
            }
            BodyKind::Chunked => {
                let Some((end, body)) = parse_chunked(&self.buffer[body_start..], self.max_bytes)?
                else {
                    return Ok(None);
                };

                (body_start + end, body)
            }
            BodyKind::UntilClose => {
                // The caller reads until the socket closes and then
                // calls `finish_until_close`.
                return Ok(None);
            }
        };

        self.buffer.drain(..consumed);
        Ok(Some(Response {
            version,
            status,
            headers,
            body,
        }))
    }

    /// Completes an until-close response once the socket hit EOF.
    pub fn finish_until_close(&mut self) -> HttpResult<Response> {
        let Some((block_end, body_start)) = find_double_newline(&self.buffer) else {
            return Err(HttpError::protocol("response ended before headers"));
        };

        let block = self.buffer[..block_end].to_vec();
        let (version, status, headers) = parse_head(&block)?;
        let body = self.buffer[body_start..].to_vec();
        if body.len() > self.max_bytes {
            return Err(HttpError::too_large(self.max_bytes));
        }

        self.buffer = Vec::new();

        Ok(Response {
            version,
            status,
            headers,
            body,
        })
    }
}

fn parse_headers<'lines>(
    lines: impl Iterator<Item = &'lines str>,
) -> HttpResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }

        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::protocol("malformed header line"));
        };

        headers.append(name.trim(), value.trim());
    }

    Ok(headers)
}

fn parse_body_kind(headers: &HeaderMap, max_bytes: usize) -> HttpResult<BodyKind> {
    if headers
        .get("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        return Ok(BodyKind::Chunked);
    }

    match headers.get("content-length") {
        Some(value) => {
            let length = value
                .parse::<usize>()
                .map_err(|_| HttpError::protocol("content-length is not a number"))?;
            if length > max_bytes {
                return Err(HttpError::too_large(max_bytes));
            }

            Ok(BodyKind::Length(length))
        }
        None => Ok(BodyKind::UntilClose),
    }
}

/// Decodes a complete chunked body; returns the end offset and bytes.
fn parse_chunked(
    rest: &[u8],
    max_bytes: usize,
) -> HttpResult<Option<(usize, Vec<u8>)>> {
    let mut cursor = 0;
    let mut body = Vec::new();

    loop {
        let Some(line_end) = find_subslice(&rest[cursor..], b"\n") else {
            return Ok(None);
        };
        let line_end = cursor + line_end;
        let size_text = std::str::from_utf8(&rest[cursor..line_end])
            .map_err(|_| HttpError::protocol("chunk size is not UTF-8"))?
            .trim_end_matches('\r');
        let size_digits = size_text.split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size_digits.trim(), 16)
            .map_err(|_| HttpError::protocol("chunk size is not hexadecimal"))?;

        cursor = line_end + 1;
        if size == 0 {
            // Trailers end at a blank line; an empty trailer section is
            // the bare terminator itself.
            let tail = &rest[cursor..];
            let end = match find_double_newline(tail) {
                Some((_, after)) => cursor + after,
                None => match bare_terminator_len(tail) {
                    Some(len) => cursor + len,
                    None => return Ok(None),
                },
            };

            return Ok(Some((end, body)));
        }

        if body.len() + size > max_bytes {
            return Err(HttpError::too_large(max_bytes));
        }
        if cursor + size > rest.len() {
            return Ok(None);
        }

        body.extend_from_slice(&rest[cursor..cursor + size]);
        cursor += size;

        let skipped = skip_chunk_terminator(rest, cursor)?;
        cursor = skipped;
    }
}

/// The length of a bare chunked terminator at the very start, if any.
fn bare_terminator_len(tail: &[u8]) -> Option<usize> {
    if tail.starts_with(b"\r\n") {
        Some(2)
    } else if tail.starts_with(b"\n") {
        Some(1)
    } else {
        None
    }
}

fn skip_chunk_terminator(rest: &[u8], mut cursor: usize) -> HttpResult<usize> {
    // Each chunk body is followed by `\r\n` (a bare `\n` is tolerated).
    if rest.get(cursor) == Some(&b'\r') {
        cursor += 1;
    }
    match rest.get(cursor) {
        Some(&b'\n') => Ok(cursor + 1),
        None => Ok(cursor),
        Some(_) => Err(HttpError::protocol("chunk misses its terminator")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Method;

    fn parser() -> ResponseParser {
        ResponseParser::new(false, MAX_RESPONSE_BYTES)
    }

    #[test]
    fn requests_serialize_exactly() {
        let mut request = Request::build(
            Method::Post,
            "http://example.com/v1",
            b"hi!".to_vec(),
        )
        .expect("builds");
        request.headers.insert("X-Test", "1");

        let wire = write_request(&request);
        let expected = concat!(
            "POST /v1 HTTP/1.1\r\n",
            "Host: example.com\r\n",
            "Accept: */*\r\n",
            "Connection: close\r\n",
            "Content-Length: 3\r\n",
            "X-Test: 1\r\n",
            "\r\n",
            "hi!",
        );

        assert_eq!(String::from_utf8_lossy(&wire), expected);
    }

    #[test]
    fn proxy_forms_serialize() {
        let request = Request::get("http://a.test/x?q=1").expect("builds");
        let proxy_wire = write_proxy_request(&request);
        let proxy = String::from_utf8_lossy(&proxy_wire);

        assert!(proxy.starts_with("GET http://a.test/x?q=1 HTTP/1.1\r\n"));

        let connect_wire = write_connect_request("a.test", 443);
        let connect = String::from_utf8_lossy(&connect_wire);
        assert!(connect.starts_with("CONNECT a.test:443 HTTP/1.1\r\n"));
        assert!(connect.contains("Host: a.test:443\r\n"));
    }

    #[test]
    fn sized_responses_parse() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\n{}");

        let response = parser.poll().expect("no error").expect("complete");
        assert_eq!(response.status, Status(404));
        assert_eq!(response.version, Version::Http11);
        assert_eq!(response.text(), "{}");
        assert!(parser.poll().expect("no error").is_none());
    }

    #[test]
    fn partial_then_complete() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 200 OK\r\nContent-Length:");
        assert!(parser.poll().expect("no error").is_none());

        parser.feed(b" 5\r\n\r\nhello");
        let response = parser.poll().expect("no error").expect("complete");

        assert_eq!(response.text(), "hello");
    }

    #[test]
    fn chunked_responses_parse() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n");
        parser.feed(b"5\r\nhello\r\n");
        assert!(parser.poll().expect("no error").is_none());

        parser.feed(b"6\r\n world\r\n0\r\n\r\n");
        let response = parser.poll().expect("no error").expect("complete");

        assert_eq!(response.text(), "hello world");
    }

    #[test]
    fn chunk_extensions_are_ignored() {
        let mut parser = parser();
        parser.feed(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;ext=1\r\nabc\r\n0\r\n\r\n",
        );

        let response = parser.poll().expect("no error").expect("complete");
        assert_eq!(response.text(), "abc");
    }

    #[test]
    fn bodyless_statuses_parse() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 204 No Content\r\nContent-Length: 9\r\n\r\nleftover");

        let response = parser.poll().expect("no error").expect("complete");
        assert_eq!(response.body.len(), 0);
    }

    #[test]
    fn until_close_finishes() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 200 OK\r\n\r\nstreamed");
        assert!(parser.until_close_needed());
        assert!(parser.poll().expect("no error").is_none());

        let response = parser.finish_until_close().expect("completes");
        assert_eq!(response.text(), "streamed");
    }

    #[test]
    fn head_requests_have_no_body() {
        let mut parser = ResponseParser::new(true, MAX_RESPONSE_BYTES);
        parser.feed(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n");

        let response = parser.poll().expect("no error").expect("complete");
        assert_eq!(response.body.len(), 0);
    }

    #[test]
    fn oversize_responses_fail() {
        let mut parser = ResponseParser::new(false, 16);
        parser.feed(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\n\r\n");

        let error = parser.poll().expect_err("too large");
        assert_eq!(error.kind, crate::error::ErrorKind::TooLarge);
    }

    #[test]
    fn malformed_heads_fail() {
        let mut one = parser();
        one.feed(b"GARBAGE\r\n\r\n");
        assert!(one.poll().is_err());

        let mut two = parser();
        two.feed(b"HTTP/1.1 banana\r\n\r\n");
        assert!(two.poll().is_err());

        let mut three = parser();
        three.feed(b"HTTP/1.1 200 OK\r\nBad-Header-Line\r\n\r\n");
        assert!(three.poll().is_err());
    }

    #[test]
    fn bare_lf_is_tolerated() {
        let mut parser = parser();
        parser.feed(b"HTTP/1.1 200\nContent-Length: 2\n\nhi");

        let response = parser.poll().expect("no error").expect("complete");
        assert_eq!(response.text(), "hi");
    }
}
