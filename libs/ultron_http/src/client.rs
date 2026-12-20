//! Blocking HTTP/1.1 client: direct sockets, TLS, forward proxies.

use std::collections::VecDeque;
use std::io::Read;
use std::io::Write;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};

use crate::codec;
use crate::codec::ResponseParser;
use crate::error::{HttpError, HttpResult};
use crate::sse::{SseEvent, SseParser};
use crate::types::{Method, Request, Response, Status};
use crate::url::Url;

/// How many redirects `send` follows before giving up.
const MAX_REDIRECTS: usize = 5;

/// A proxy endpoint with the routes it covers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProxyConfig {
    /// Proxy URL, `http://host:port`.
    pub url: String,
    /// Hosts this proxy is bypassed for; `*` matches everything.
    pub no_proxy: Vec<String>,
}

impl ProxyConfig {
    /// Reads `http_proxy`, `https_proxy`, and `no_proxy` (either case).
    pub fn from_env() -> Option<ProxyConfig> {
        let no_proxy = env_first(&["NO_PROXY", "no_proxy"])
            .map(|list| {
                list.split(',')
                    .map(|entry| entry.trim().to_string())
                    .filter(|entry| !entry.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let url = env_first(&["HTTPS_PROXY", "https_proxy"])
            .or_else(|| env_first(&["HTTP_PROXY", "http_proxy"]))?;

        Some(ProxyConfig { url, no_proxy })
    }

    /// Whether `host` bypasses this proxy.
    pub fn bypassed(&self, host: &str) -> bool {
        self.no_proxy.iter().any(|entry| {
            if entry == "*" || host.eq_ignore_ascii_case(entry) {
                return true;
            }

            let labels: Vec<&str> = entry.trim_start_matches('.').split('.').collect();
            let host_labels: Vec<&str> = host.split('.').collect();
            if host_labels.len() < labels.len() {
                return false;
            }

            host_labels[host_labels.len() - labels.len()..]
                .iter()
                .zip(&labels)
                .all(|(host_label, entry_label)| {
                    host_label.eq_ignore_ascii_case(entry_label)
                })
        })
    }
}

fn env_first(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok())
        .filter(|value| !value.trim().is_empty())
}

/// A connected socket, plain or TLS.
enum Transport {
    Plain(TcpStream),
    Tls(TlsStream<TcpStream>),
}

impl Read for Transport {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Transport::Plain(stream) => stream.read(buffer),
            Transport::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for Transport {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Transport::Plain(stream) => stream.write(buffer),
            Transport::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Transport::Plain(stream) => stream.flush(),
            Transport::Tls(stream) => stream.flush(),
        }
    }
}

/// A blocking client. Cloning shares configuration only; every request
/// opens a fresh connection, as the `Connection: close` default
/// requests.
#[derive(Clone)]
pub struct Client {
    timeout: Option<Duration>,
    max_bytes: usize,
    proxy: Option<ProxyConfig>,
    tls: Option<Arc<TlsContext>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter
            .debug_struct("Client")
            .field("timeout", &self.timeout)
            .field("max_bytes", &self.max_bytes)
            .field("proxy", &self.proxy)
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

impl Client {
    /// A client with system certificate verification and env proxies.
    pub fn new() -> HttpResult<Client> {
        let mut context = TlsContext::new(TlsMode::Client, min_version())
            .map_err(|error| HttpError::io(error.detail))?;
        context
            .verify_server_certificates()
            .map_err(|error| HttpError::io(error.detail))?;

        Ok(Client {
            timeout: None,
            max_bytes: codec::MAX_RESPONSE_BYTES,
            proxy: ProxyConfig::from_env(),
            tls: Some(Arc::new(context)),
        })
    }

    /// A client without TLS, for plain endpoints and explicit sockets.
    pub fn plain() -> Client {
        Client {
            timeout: None,
            max_bytes: codec::MAX_RESPONSE_BYTES,
            proxy: None,
            tls: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Client {
        self.timeout = Some(timeout);
        self
    }

    /// Overrides the proxy entirely; `None` disables proxying.
    pub fn with_proxy(mut self, proxy: Option<ProxyConfig>) -> Client {
        self.proxy = proxy;
        self
    }

    /// Supplies TLS settings for https, replacing the defaults.
    pub fn with_tls(mut self, context: TlsContext) -> Client {
        self.tls = Some(Arc::new(context));
        self
    }

    /// Sends the request and follows up to five redirects.
    pub fn send(&self, request: &Request) -> HttpResult<Response> {
        let mut current = request.clone();
        for _ in 0..=MAX_REDIRECTS {
            let response = self.send_once(&current)?;
            if !response.status.is_redirect() {
                return Ok(response);
            }

            let location = response
                .headers
                .get("location")
                .ok_or_else(|| HttpError::protocol("redirect without a location"))?;
            current = redirect_request(&current, location, response.status)?;
        }

        Err(HttpError::protocol("too many redirects"))
    }

    /// Sends one request over one connection and buffers the response.
    pub fn send_once(&self, request: &Request) -> HttpResult<Response> {
        let (mut transport, absolute_form) = self.open(request)?;
        let wire = self.wire_bytes(request, absolute_form);
        write_all(&mut transport, &wire)?;

        let mut parser =
            ResponseParser::new(request.method == Method::Head, self.max_bytes);
        let mut chunk = [0u8; 8192];

        loop {
            if parser.until_close_needed() {
                drain_until_close(&mut transport, &mut parser, &mut chunk)?;
                return parser.finish_until_close();
            }

            match parser.poll()? {
                Some(response) => return Ok(response),
                None => {}
            }

            let read = read_transport(&mut transport, &mut chunk)?;
            if read == 0 {
                return Err(HttpError::protocol(
                    "connection closed before the response completed",
                ));
            }

            parser.feed(&chunk[..read]);
        }
    }

    /// Sends a request and returns its response as an event stream;
    /// the status and content type are validated up front.
    ///
    /// Streams that end at EOF deliver events as they arrive; sized
    /// and chunked streams are buffered first, because their framing
    /// needs the whole body.
    pub fn send_sse(&self, request: &Request) -> HttpResult<SseStream> {
        let (mut transport, absolute_form) = self.open(request)?;
        let wire = self.wire_bytes(request, absolute_form);
        write_all(&mut transport, &wire)?;

        let mut head_bytes = Vec::new();
        let mut chunk = [0u8; 8192];
        let (head, leftover) = loop {
            if let Some((block, rest)) = codec::take_header_block(&head_bytes) {
                let head = codec::parse_head(block)?;
                break (head, rest.to_vec());
            }

            let read = read_transport(&mut transport, &mut chunk)?;
            if read == 0 {
                return Err(HttpError::protocol(
                    "connection closed before the response head",
                ));
            }

            head_bytes.extend_from_slice(&chunk[..read]);
        };

        let (_, status, headers) = head;
        require_event_stream(status, &headers)?;

        if codec::body_ends_at_close(status, &headers) {
            return Ok(SseStream::live(transport, leftover));
        }

        // Framed bodies need the length markers, so a fresh request
        // buffers the whole body.
        let response = self.send_once(request)?;
        require_event_stream(response.status, &response.headers)?;

        Ok(SseStream::buffered(response.body))
    }

    /// Which bytes go on the wire: absolute form only when the proxy
    /// forwards the request itself, never inside a tunnel.
    fn wire_bytes(&self, request: &Request, absolute_form: bool) -> Vec<u8> {
        if absolute_form {
            codec::write_proxy_request(request)
        } else {
            codec::write_request(request)
        }
    }

    /// Opens a connection and reports whether the request must take
    /// absolute form on it.
    fn open(&self, request: &Request) -> HttpResult<(Transport, bool)> {
        let url = &request.url;

        if let Some(proxy) = self.proxy_for(url) {
            let proxy_url = Url::parse(&proxy.url)
                .map_err(|error| HttpError::protocol(error.detail))?;
            let socket = self.tcp_connect(&proxy_url.host, proxy_url.port)?;

            if !url.is_tls() {
                // The proxy forwards plain requests by absolute URL.
                return Ok((Transport::Plain(socket), true));
            }

            let tunnel = self.open_tunnel(socket, url)?;
            let stream = self.tls_over(tunnel)?;

            return Ok((Transport::Tls(stream), false));
        }

        let socket = self.tcp_connect(&url.host, url.port)?;
        if url.is_tls() {
            let stream = self.tls_over(socket)?;

            return Ok((Transport::Tls(stream), false));
        }

        Ok((Transport::Plain(socket), false))
    }

    /// Handshakes TLS over an already-connected socket.
    fn tls_over(&self, socket: TcpStream) -> HttpResult<TlsStream<TcpStream>> {
        let context = self.tls.as_ref().ok_or_else(|| {
            HttpError::io("this client has no TLS configuration for https")
        })?;

        TlsStream::client_connect(context, socket)
            .map_err(|error| HttpError::io(error.detail))
    }

    /// Negotiates a CONNECT tunnel through `socket` to `url`.
    fn open_tunnel(&self, mut socket: TcpStream, url: &Url) -> HttpResult<TcpStream> {
        let connect = codec::write_connect_request(&url.host, url.port);
        write_all(&mut socket, &connect)?;

        let mut parser = ResponseParser::new(true, self.max_bytes);
        let mut chunk = [0u8; 1024];
        let response = loop {
            match parser.poll()? {
                Some(response) => break response,
                None => {}
            }

            let read = socket
                .read(&mut chunk)
                .map_err(|error| HttpError::io(error.to_string()))?;
            if read == 0 {
                return Err(HttpError::protocol(
                    "proxy closed before answering CONNECT",
                ));
            }

            parser.feed(&chunk[..read]);
        };

        if !(200..300).contains(&response.status.0) {
            return Err(HttpError::protocol(format!(
                "proxy refused the tunnel with {}",
                response.status.0
            )));
        }

        Ok(socket)
    }

    /// The proxy covering this URL, when one is configured and not
    /// bypassed.
    fn proxy_for(&self, url: &Url) -> Option<&ProxyConfig> {
        let proxy = self.proxy.as_ref()?;
        if proxy.bypassed(&url.host) {
            return None;
        }

        Some(proxy)
    }

    fn tcp_connect(&self, host: &str, port: u16) -> HttpResult<TcpStream> {
        use std::net::ToSocketAddrs;

        let addresses = (host, port)
            .to_socket_addrs()
            .map_err(|error| HttpError::io(error.to_string()))?;

        let mut last_error = HttpError::io("no addresses resolved");
        for address in addresses {
            let attempt = match self.timeout {
                Some(timeout) => TcpStream::connect_timeout(&address, timeout),
                None => TcpStream::connect(address),
            };

            match attempt {
                Ok(stream) => return finish_connect(stream, self.timeout),
                Err(error) => last_error = HttpError::io(error.to_string()),
            }
        }

        Err(last_error)
    }
}

/// Applies the socket timeouts to a freshly connected stream.
fn finish_connect(
    stream: TcpStream,
    timeout: Option<Duration>,
) -> HttpResult<TcpStream> {
    stream
        .set_read_timeout(timeout)
        .map_err(|error| HttpError::io(error.to_string()))?;
    stream
        .set_write_timeout(timeout)
        .map_err(|error| HttpError::io(error.to_string()))?;

    Ok(stream)
}

impl Default for Client {
    fn default() -> Client {
        Client::plain()
    }
}

fn read_transport(
    transport: &mut Transport,
    chunk: &mut [u8; 8192],
) -> HttpResult<usize> {
    transport
        .read(chunk)
        .map_err(|error| HttpError::io(error.to_string()))
}

/// Reads until EOF for bodies without a length, honoring the ceiling.
fn drain_until_close(
    transport: &mut Transport,
    parser: &mut ResponseParser,
    chunk: &mut [u8; 8192],
) -> HttpResult<()> {
    loop {
        let read = read_transport(transport, chunk)?;
        if read == 0 {
            return Ok(());
        }

        parser.feed(&chunk[..read]);
        if parser.buffered() > parser.max_bytes() {
            return Err(HttpError::too_large(parser.max_bytes()));
        }
    }
}

fn write_all(transport: &mut impl Write, bytes: &[u8]) -> HttpResult<()> {
    transport
        .write_all(bytes)
        .and_then(|()| transport.flush())
        .map_err(|error| HttpError::io(error.to_string()))
}

/// A `text/event-stream` response as a sequence of events.
///
/// Bodies without a length stream live as chunks arrive; framed bodies
/// replay from a buffer once complete.
pub struct SseStream {
    body: SseBody,
    sse: SseParser,
    events: VecDeque<SseEvent>,
    ended: bool,
}

enum SseBody {
    Live(Transport),
    Buffered,
}

impl std::fmt::Debug for SseStream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter
            .debug_struct("SseStream")
            .field("ended", &self.ended)
            .finish()
    }
}

impl SseStream {
    fn live(transport: Transport, leftover: Vec<u8>) -> SseStream {
        let mut stream = SseStream {
            body: SseBody::Live(transport),
            sse: SseParser::new(),
            events: VecDeque::new(),
            ended: false,
        };

        let arrived = stream.sse.feed(&leftover);
        stream.events.extend(arrived);

        stream
    }

    fn buffered(body: Vec<u8>) -> SseStream {
        let mut sse = SseParser::new();
        let mut events = VecDeque::from(sse.feed(&body));
        events.extend(sse.finish());

        SseStream {
            body: SseBody::Buffered,
            sse,
            events,
            ended: false,
        }
    }

    /// The next event, or `None` once the stream ended.
    pub fn next_event(&mut self) -> HttpResult<Option<SseEvent>> {
        loop {
            if let Some(event) = self.events.pop_front() {
                return Ok(Some(event));
            }
            if self.ended {
                return Ok(None);
            }

            let read = match self.read_chunk()? {
                Some(read) => read,
                None => {
                    let remaining = self.sse.finish();
                    self.events.extend(remaining);
                    self.ended = true;
                    continue;
                }
            };

            let arrived = self.sse.feed(&read);
            self.events.extend(arrived);
        }
    }

    /// Reads the next wire chunk; `None` marks end of stream.
    fn read_chunk(&mut self) -> HttpResult<Option<Vec<u8>>> {
        let SseBody::Live(transport) = &mut self.body else {
            return Ok(None);
        };

        let mut chunk = vec![0u8; 8192];
        let read = transport
            .read(&mut chunk)
            .map_err(|error| HttpError::io(error.to_string()))?;
        if read == 0 {
            return Ok(None);
        }

        chunk.truncate(read);
        Ok(Some(chunk))
    }
}

/// Rejects heads that are not a successful event stream.
fn require_event_stream(status: Status, headers: &crate::headers::HeaderMap) -> HttpResult<()> {
    if !status.is_success() {
        return Err(HttpError::protocol(format!(
            "SSE endpoint returned {} {}",
            status.0,
            status.reason()
        )));
    }

    let content_type = headers.get("content-type").unwrap_or_default();
    if !content_type.starts_with("text/event-stream") {
        return Err(HttpError::protocol(
            "SSE endpoint did not answer text/event-stream",
        ));
    }

    Ok(())
}

/// Rebuilds a request for a redirect target.
fn redirect_request(
    current: &Request,
    location: &str,
    status: Status,
) -> HttpResult<Request> {
    let url = if location.contains("://") {
        Url::parse(location)?
    } else {
        let base = format!("{}://{}", current.url.scheme, current.url.host_header());
        let joined = if location.starts_with('/') {
            format!("{base}{location}")
        } else {
            let directory = match current.url.path.rfind('/') {
                Some(index) => &current.url.path[..=index],
                None => "/",
            };

            format!("{base}{directory}{location}")
        };

        Url::parse(&joined)?
    };

    let method = match (status.0, &current.method) {
        (303, _) => Method::Get,
        (301, Method::Post) | (302, Method::Post) => Method::Get,
        _ => current.method.clone(),
    };
    let body = if method == Method::Get {
        Vec::new()
    } else {
        current.body.clone()
    };

    Ok(Request {
        method,
        url,
        headers: current.headers.clone(),
        body,
    })
}

#[cfg(all(test, not(feature = "rattle")))]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use std::net::TcpListener;
    use std::path::PathBuf;

    /// Serves one canned response for the next accepted connection.
    fn serve_once(response: &'static str) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("client arrives");
            socket.write_all(response.as_bytes()).expect("writes");
        });

        address
    }

    fn read_request_head(socket: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut chunk = [0u8; 1024];
        while !head.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).expect("reads");
            head.extend_from_slice(&chunk[..read]);
        }

        String::from_utf8_lossy(&head).into_owned()
    }

    #[test]
    fn plain_requests_round_trip() {
        let address = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello");
        let client = Client::plain();
        let url = format!("http://{address}/v1/things");

        let response = client
            .send(&Request::post(&url, b"{}".to_vec()).expect("builds"))
            .expect("round trip");

        assert_eq!(response.status, Status(200));
        assert_eq!(response.text(), "hello");
    }

    #[test]
    fn redirects_are_followed() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        std::thread::spawn(move || {
            let (mut first, _) = listener.accept().expect("first client");
            let request = read_request_head(&mut first);
            assert!(request.contains("GET /a HTTP/1.1"));

            first
                .write_all(b"HTTP/1.1 302 Found\r\nLocation: /b\r\n\r\n")
                .expect("redirects");
            // The redirect response has no length; the client only
            // finishes it at EOF, so the socket must close now.
            drop(first);

            let (mut second, _) = listener.accept().expect("second client");
            let request = read_request_head(&mut second);
            assert!(request.contains("GET /b HTTP/1.1"));

            second
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .expect("answers");
        });

        let client = Client::plain();
        let url = format!("http://{address}/a");

        let response = client
            .send(&Request::get(&url).expect("builds"))
            .expect("round trip");

        assert_eq!(response.text(), "ok");
    }

    #[test]
    fn posts_following_redirects_become_gets() {
        let request = Request::post("http://a.test/dir/page", b"x".to_vec())
            .expect("builds");
        let next = redirect_request(&request, "/b", Status(302)).expect("joins");

        assert_eq!(next.method, Method::Get);
        assert!(next.body.is_empty());

        let kept = redirect_request(&request, "/c", Status(307)).expect("joins");
        assert_eq!(kept.method, Method::Post);
        assert_eq!(kept.body, b"x".to_vec());
    }

    #[test]
    fn relative_targets_rebuild() {
        let request = Request::get("http://a.test/dir/page").expect("builds");
        let next = redirect_request(&request, "../other", Status(302)).expect("joins");

        assert_eq!(next.url.path_and_query(), "/other");

        let absolute = redirect_request(&request, "https://b.test/z", Status(301))
            .expect("parses");
        assert!(absolute.url.is_tls());
    }

    #[test]
    fn stalled_servers_time_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        std::thread::spawn(move || {
            let (_socket, _) = listener.accept().expect("client arrives");
            std::thread::sleep(Duration::from_millis(600));
        });

        let client = Client::plain().with_timeout(Duration::from_millis(100));
        let url = format!("http://{address}/slow");
        let error = client
            .send(&Request::get(&url).expect("builds"))
            .expect_err("stalls");

        assert_eq!(error.kind, ErrorKind::Io);
        let detail = error.detail.to_lowercase();
        assert!(
            detail.contains("timed out") || detail.contains("temporarily unavailable"),
            "unexpected detail: {detail}"
        );
    }

    #[test]
    fn closed_responses_error() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("client arrives");
            let _ = read_request_head(&mut socket);
            // Closes without sending the promised body bytes.
        });

        let client = Client::plain();
        let url = format!("http://{address}/short");
        let error = client
            .send(&Request::get(&url).expect("builds"))
            .expect_err("truncated");

        assert_eq!(error.kind, ErrorKind::Protocol);
    }

    #[test]
    fn no_proxy_lists_match_suffixes() {
        let config = ProxyConfig {
            url: "http://proxy.test:8080".to_string(),
            no_proxy: vec!["localhost".to_string(), ".internal.test".to_string()],
        };

        assert!(config.bypassed("localhost"));
        assert!(config.bypassed("api.internal.test"));
        assert!(!config.bypassed("api.external.test"));
    }

    #[test]
    fn proxies_forward_http_absolute_forms() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("proxy binds");
        let proxy_address = listener.local_addr().expect("proxy address");

        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("client arrives");
            let head = read_request_head(&mut socket);
            assert!(head.starts_with("GET http://origin.test/data HTTP/1.1"));

            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nvia px")
                .expect("answers");
        });

        let client = Client::plain().with_proxy(Some(ProxyConfig {
            url: format!("http://{proxy_address}"),
            no_proxy: Vec::new(),
        }));

        let response = client
            .send(&Request::get("http://origin.test/data").expect("builds"))
            .expect("round trip");

        assert_eq!(response.text(), "via px");
    }

    #[test]
    fn no_proxy_bypasses_direct_connections() {
        let address = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nlocal");
        let client = Client::plain().with_proxy(Some(ProxyConfig {
            url: "http://127.0.0.1:1".to_string(),
            no_proxy: vec!["127.0.0.1".to_string()],
        }));

        let url = format!("http://{address}/bypassed");
        let response = client
            .send(&Request::get(&url).expect("builds"))
            .expect("round trip");

        assert_eq!(response.text(), "local");
    }

    #[test]
    fn sse_streams_live_events() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");

        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("client arrives");
            let _ = read_request_head(&mut socket);

            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .expect("head writes");
            socket.write_all(b": connected\n\n").expect("connects");
            socket
                .write_all(b"data: {\"n\":1}\n\ndata: [DONE]\n\n")
                .expect("frames write");
            // The stream has no length; the client ends it at EOF.
            let _ = socket.shutdown(std::net::Shutdown::Write);
        });

        let client = Client::plain();
        let url = format!("http://{address}/stream");
        let mut stream = client
            .send_sse(&Request::get(&url).expect("builds"))
            .expect("stream opens");

        let first = stream.next_event().expect("parses").expect("arrives");
        assert_eq!(first.data, "{\"n\":1}");

        let done = stream.next_event().expect("parses").expect("arrives");
        assert!(done.is_done_sentinel());

        assert!(stream.next_event().expect("parses").is_none());
    }

    #[test]
    fn sse_rejects_non_streams() {
        let address = serve_once("HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nplain");
        let client = Client::plain();
        let url = format!("http://{address}/json");

        let error = client
            .send_sse(&Request::get(&url).expect("builds"))
            .expect_err("not a stream");

        assert_eq!(error.kind, ErrorKind::Protocol);
    }

    #[test]
    fn sse_rejects_error_statuses() {
        let address =
            serve_once("HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n");
        let client = Client::plain();
        let url = format!("http://{address}/failing");

        let error = client
            .send_sse(&Request::get(&url).expect("builds"))
            .expect_err("server error");

        assert!(error.detail.contains("500"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ultron-http-{name}"));
        std::fs::create_dir_all(&dir).expect("dir creates");

        dir
    }

    fn generate_pair(dir: &PathBuf) -> Option<(String, String)> {
        let key = dir.join("key.pem");
        let cert = dir.join("cert.pem");
        let status = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-keyout",
                key.to_str()?,
                "-out",
                cert.to_str()?,
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
            ])
            .output()
            .ok()?;

        if !status.status.success() {
            return None;
        }

        Some((
            cert.to_string_lossy().into_owned(),
            key.to_string_lossy().into_owned(),
        ))
    }

    /// A local TLS server answering one request over TLS.
    fn tls_server(
        dir_name: &'static str,
    ) -> Option<(std::net::SocketAddr, std::thread::JoinHandle<()> )> {
        let dir = temp_dir(dir_name);
        let (cert, key) = generate_pair(&dir)?;

        let context = TlsContext::new(TlsMode::Server, min_version())
            .expect("context creates");
        context.load_certificate_chain(&cert).expect("chain loads");
        context.load_private_key(&key).expect("key loads");

        let listener = TcpListener::bind("127.0.0.1:0").expect("listener binds");
        let address = listener.local_addr().expect("address reads");
        let thread = std::thread::spawn(move || {
            let (socket, _) = listener.accept().expect("client arrives");
            // A rejected client fails the handshake; that is expected
            // in some tests, so a failure here is not a panic.
            let Ok(mut stream) = TlsStream::server_accept(&context, socket) else {
                return;
            };

            let mut head = [0u8; 512];
            let read = stream.read(&mut head).expect("reads");
            assert!(String::from_utf8_lossy(&head[..read]).contains("GET /"));

            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecure")
                .expect("writes");
            let _ = stream.shutdown();
        });

        Some((address, thread))
    }

    fn unverified_client() -> Client {
        let context = TlsContext::new(TlsMode::Client, min_version()).expect("context");

        Client::plain().with_tls(context).with_proxy(None)
    }

    #[test]
    fn https_round_trips_over_tls() {
        let Some((address, thread)) = tls_server("direct") else {
            eprintln!("skipping: openssl CLI unavailable");
            return;
        };

        let client = unverified_client();
        let url = format!("https://{address}/");
        let response = client
            .send(&Request::get(&url).expect("builds"))
            .expect("round trip");

        assert_eq!(response.text(), "secure");
        thread.join().expect("server exits");
    }

    #[test]
    fn https_rejects_unverified_chains() {
        let Some((address, thread)) = tls_server("reject") else {
            eprintln!("skipping: openssl CLI unavailable");
            return;
        };

        let client = Client::new().expect("client creates").with_proxy(None);
        let url = format!("https://{address}/");
        let error = client
            .send(&Request::get(&url).expect("builds"))
            .expect_err("self-signed must fail");

        assert_eq!(error.kind, ErrorKind::Io);
        assert!(error.detail.contains("verify") || error.detail.contains("handshake"));
        thread.join().expect("server exits");
    }

    #[test]
    fn proxies_tunnel_https() {
        let Some((address, thread)) = tls_server("tunneled") else {
            eprintln!("skipping: openssl CLI unavailable");
            return;
        };

        let proxy = TcpListener::bind("127.0.0.1:0").expect("proxy binds");
        let proxy_address = proxy.local_addr().expect("proxy address");

        let tunnel = std::thread::spawn(move || {
            let (mut socket, _) = proxy.accept().expect("client arrives");
            let head = read_request_head(&mut socket);
            assert!(head.starts_with("CONNECT "));

            let target = TcpStream::connect(address).expect("target opens");
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .expect("tunnel grants");

            relay(socket, target);
        });

        let client = unverified_client().with_proxy(Some(ProxyConfig {
            url: format!("http://{proxy_address}"),
            no_proxy: Vec::new(),
        }));
        let url = format!("https://{address}/");

        let response = client
            .send(&Request::get(&url).expect("builds"))
            .expect("round trip");

        assert_eq!(response.text(), "secure");
        tunnel.join().expect("proxy exits");
        thread.join().expect("server exits");
    }

    /// Pumps bytes both ways until either side closes.
    fn relay(client: TcpStream, target: TcpStream) {
        let upstream = client.try_clone().expect("clones client");
        let downstream = target.try_clone().expect("clones target");
        let pump = std::thread::spawn(move || copy_bytes(upstream, downstream));

        copy_bytes(target, client);
        pump.join().expect("pump exits");
    }

    fn copy_bytes(mut from: TcpStream, mut to: TcpStream) {
        let mut buffer = [0u8; 4096];
        loop {
            match from.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if to.write_all(&buffer[..read]).is_err() {
                        break;
                    }
                }
            }
        }
    }
}
