//! One blocking HTTP exchange, for callers on host request threads (the Hindsight client, the
//! judge seat): a request, its status, its `retry-after` header and (for a 2xx answer) its body
//! read up to a size limit, cancelled by a signal or a deadline. [`ReqwestTransport`] is the real
//! one.

use kernel::Signal;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};
use ultron_http::codec::{self, ResponseParser};
use ultron_http::error::{ErrorKind, HttpError};
use ultron_http::types::{Method, Request};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const READ_CHUNK_BYTES: usize = 8192;

/// One request as the client builds it. `headers` are final (names lower-case, values validated).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// A status, its `retry-after` header (as sent, any status) and, for a 2xx status only, the whole
/// body (empty when there is none). A non-2xx body is never read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HttpResponse {
    pub status: u16,
    pub retry_after: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// The deadline passed before the body was read.
    Timeout,
    /// The signal was aborted before the body was read.
    Aborted,
    /// A 2xx answer declared, or streamed, more than the limit.
    TooLarge,
    /// No answer: connection, protocol or redirect (redirects are refused, not followed).
    Failed,
}

/// Sends one request. A 2xx answer whose `content-length` (read as a JavaScript `Number`) exceeds
/// `max_bytes`, or whose body grows past it, is [`TransportError::TooLarge`]; the deadline
/// (`timeout` from the call) and the signal cover the whole exchange, body included.
pub trait Transport: Send + Sync {
    fn send(
        &self,
        request: HttpRequest,
        max_bytes: usize,
        timeout: Duration,
        signal: &Signal,
    ) -> Result<HttpResponse, TransportError>;
}

/// Blocking HTTP/1.1 transport backed by `ultron_http` and `tls_crypto_shim`. No proxy (as Node's
/// fetch), no redirects, no decompression.
pub struct ReqwestTransport {
    _private: (),
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, String> {
        build_tls_context()?;
        Ok(Self { _private: () })
    }
}

fn build_tls_context() -> Result<TlsContext, String> {
    let mut context =
        TlsContext::new(TlsMode::Client, min_version()).map_err(|error| error.detail)?;
    context
        .verify_server_certificates()
        .map_err(|error| error.detail)?;

    Ok(context)
}

enum Stream {
    Plain(TcpStream),
    Tls(TlsStream<TcpStream>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.read(buf),
            Stream::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.write(buf),
            Stream::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.flush(),
            Stream::Tls(stream) => stream.flush(),
        }
    }
}

/// `Number(length) > max` for a `content-length` value; the HTTP stack has already rejected
/// malformed ones.
fn declared_over(length: &str, max: usize) -> bool {
    length.trim().parse::<f64>().is_ok_and(|num| num > max as f64)
}

fn is_token_byte(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'#'..=b'\''
            | b'*'
            | b'+'
            | b'-'
            | b'.'
            | b'^'..=b'`'
            | b'|'
            | b'~'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b'a'..=b'z'
    )
}

fn is_valid_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7f))
}

fn parse_method(method: &str) -> Result<Method, TransportError> {
    if method.is_empty() || !method.bytes().all(is_token_byte) {
        return Err(TransportError::Failed);
    }

    let parsed = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "DELETE" => Method::Delete,
        "PATCH" => Method::Patch,
        "HEAD" => Method::Head,
        "OPTIONS" => Method::Options,
        other => Method::Other(other.to_string()),
    };

    Ok(parsed)
}

fn build_request(request: HttpRequest) -> Result<Request, TransportError> {
    let method = parse_method(&request.method)?;
    let body = request.body.unwrap_or_default();
    let mut built = Request::build(method, &request.url, body)
        .map_err(|_| TransportError::Failed)?;

    for (name, value) in &request.headers {
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(TransportError::Failed);
        }
        if !is_valid_header_value(value) {
            return Err(TransportError::Failed);
        }
        built.headers.remove(name);
    }

    for (name, value) in &request.headers {
        built.headers.append(name, value);
    }

    Ok(built)
}

fn remaining_timeout(deadline: Instant, signal: &Signal) -> Result<Duration, TransportError> {
    if signal.is_aborted() {
        return Err(TransportError::Aborted);
    }

    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(TransportError::Timeout);
    }

    Ok(remaining)
}

fn classify_io(error: &io::Error, deadline: Instant, signal: &Signal) -> TransportError {
    if signal.is_aborted() {
        return TransportError::Aborted;
    }

    let timed_out = matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    );
    if timed_out || Instant::now() >= deadline {
        return TransportError::Timeout;
    }

    TransportError::Failed
}

fn classify_http(error: &HttpError) -> TransportError {
    if error.kind == ErrorKind::TooLarge {
        TransportError::TooLarge
    } else {
        TransportError::Failed
    }
}

fn connect_socket(
    host: &str,
    port: u16,
    deadline: Instant,
    signal: &Signal,
) -> Result<TcpStream, TransportError> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| TransportError::Failed)?;

    let mut last_error = TransportError::Failed;
    for address in addresses {
        let budget = remaining_timeout(deadline, signal)?;
        match TcpStream::connect_timeout(&address, budget) {
            Ok(socket) => return Ok(socket),
            Err(error) => last_error = classify_io(&error, deadline, signal),
        }
    }

    Err(last_error)
}

fn apply_timeouts(socket: &TcpStream, timeout: Duration) -> Result<(), TransportError> {
    socket
        .set_read_timeout(Some(timeout))
        .map_err(|_| TransportError::Failed)?;
    socket
        .set_write_timeout(Some(timeout))
        .map_err(|_| TransportError::Failed)?;

    Ok(())
}

fn open_stream(
    socket: TcpStream,
    use_tls: bool,
    deadline: Instant,
    signal: &Signal,
) -> Result<Stream, TransportError> {
    if !use_tls {
        return Ok(Stream::Plain(socket));
    }

    let context = build_tls_context().map_err(|_| TransportError::Failed)?;
    let tls_stream = TlsStream::client_connect(&context, socket).map_err(|_| {
        if signal.is_aborted() {
            TransportError::Aborted
        } else if Instant::now() >= deadline {
            TransportError::Timeout
        } else {
            TransportError::Failed
        }
    })?;

    Ok(Stream::Tls(tls_stream))
}

struct Connection {
    stream: Stream,
    control: TcpStream,
    deadline: Instant,
    signal: Signal,
}

impl Connection {
    fn read_chunk(&mut self, chunk: &mut [u8]) -> Result<usize, TransportError> {
        let timeout = remaining_timeout(self.deadline, &self.signal)?;
        apply_timeouts(&self.control, timeout)?;

        self.stream
            .read(chunk)
            .map_err(|error| classify_io(&error, self.deadline, &self.signal))
    }

    fn read_head_bytes(&mut self) -> Result<(Vec<u8>, usize), TransportError> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; READ_CHUNK_BYTES];

        loop {
            if let Some((_, leftover)) = codec::take_header_block(&buffer) {
                let header_len = buffer.len() - leftover.len();
                return Ok((buffer, header_len));
            }
            if buffer.len() > MAX_HEADER_BYTES {
                return Err(TransportError::Failed);
            }

            let read = self.read_chunk(&mut chunk)?;
            if read == 0 {
                return Err(TransportError::Failed);
            }

            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn drain_until_close(
        &mut self,
        parser: &mut ResponseParser,
        header_len: usize,
        max_bytes: usize,
    ) -> Result<Vec<u8>, TransportError> {
        let mut chunk = [0u8; READ_CHUNK_BYTES];

        loop {
            if parser.buffered().saturating_sub(header_len) > max_bytes {
                return Err(TransportError::TooLarge);
            }

            let read = self.read_chunk(&mut chunk)?;
            if read == 0 {
                break;
            }

            parser.feed(&chunk[..read]);
        }

        let response = parser
            .finish_until_close()
            .map_err(|error| classify_http(&error))?;
        Ok(response.body)
    }

    fn read_body_limited(
        &mut self,
        initial: Vec<u8>,
        header_len: usize,
        head_only: bool,
        max_bytes: usize,
    ) -> Result<Vec<u8>, TransportError> {
        let mut parser = ResponseParser::new(head_only, max_bytes);
        parser.feed(&initial);

        let mut chunk = [0u8; READ_CHUNK_BYTES];
        loop {
            if parser.until_close_needed() {
                return self.drain_until_close(&mut parser, header_len, max_bytes);
            }

            match parser.poll() {
                Ok(Some(response)) => return Ok(response.body),
                Ok(None) => {}
                Err(error) => return Err(classify_http(&error)),
            }

            let read = self.read_chunk(&mut chunk)?;
            if read == 0 {
                return Err(TransportError::Failed);
            }

            parser.feed(&chunk[..read]);
        }
    }
}

fn exchange(
    request: Request,
    max_bytes: usize,
    deadline: Instant,
    signal: &Signal,
) -> Result<HttpResponse, TransportError> {
    let socket = connect_socket(&request.url.host, request.url.port, deadline, signal)?;
    apply_timeouts(&socket, remaining_timeout(deadline, signal)?)?;

    let control = socket.try_clone().map_err(|_| TransportError::Failed)?;
    let abort_socket = socket.try_clone().map_err(|_| TransportError::Failed)?;
    let _abort_link = signal.link(move |_| {
        let _ = abort_socket.shutdown(Shutdown::Both);
    });

    let mut conn = Connection {
        stream: open_stream(socket, request.url.is_tls(), deadline, signal)?,
        control,
        deadline,
        signal: signal.clone(),
    };

    let wire = codec::write_request(&request);
    conn.stream
        .write_all(&wire)
        .and_then(|()| conn.stream.flush())
        .map_err(|error| classify_io(&error, deadline, signal))?;

    let (head_buffer, header_len) = conn.read_head_bytes()?;
    let Some((head_block, _)) = codec::take_header_block(&head_buffer) else {
        return Err(TransportError::Failed);
    };
    let (_, status, headers) =
        codec::parse_head(head_block).map_err(|_| TransportError::Failed)?;

    let status_code = status.0;
    let retry_after = headers.get("retry-after").map(str::to_owned);
    if !(200..300).contains(&status_code) {
        return Ok(HttpResponse {
            status: status_code,
            retry_after,
            body: Vec::new(),
        });
    }

    if let Some(length) = headers.get("content-length")
        && declared_over(length, max_bytes)
    {
        return Err(TransportError::TooLarge);
    }

    let head_only = request.method == Method::Head;
    let body = conn.read_body_limited(head_buffer, header_len, head_only, max_bytes)?;

    Ok(HttpResponse {
        status: status_code,
        retry_after,
        body,
    })
}

impl Transport for ReqwestTransport {
    fn send(
        &self,
        request: HttpRequest,
        max_bytes: usize,
        timeout: Duration,
        signal: &Signal,
    ) -> Result<HttpResponse, TransportError> {
        if signal.is_aborted() {
            return Err(TransportError::Aborted);
        }

        let built = build_request(request)?;
        if timeout.is_zero() {
            return Err(TransportError::Timeout);
        }

        let deadline = Instant::now() + timeout;
        let (done, outcome) = mpsc::channel();
        let abort_sender = done.clone();
        let _link = signal.link(move |_| {
            let _ = abort_sender.send(Err(TransportError::Aborted));
        });

        let worker_signal = signal.clone();
        let spawned = std::thread::Builder::new()
            .name("blocking-http".into())
            .spawn(move || {
                let result = exchange(built, max_bytes, deadline, &worker_signal);
                let _ = done.send(result);
            });
        if spawned.is_err() {
            return Err(TransportError::Failed);
        }

        match outcome.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(TransportError::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) if signal.is_aborted() => {
                Err(TransportError::Aborted)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(TransportError::Failed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Condvar, Mutex};

    fn spawn_server(
        handler: impl FnOnce(std::net::TcpStream) + Send + 'static,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                handler(stream);
            }
        });

        (format!("http://{addr}"), handle)
    }

    fn read_http_head(stream: &mut std::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 256];
        while !buf.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = stream.read(&mut chunk).unwrap_or(0);
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
        }

        String::from_utf8_lossy(&buf).into_owned()
    }

    fn get_request(url: String) -> HttpRequest {
        HttpRequest {
            method: "GET".into(),
            url,
            headers: Vec::new(),
            body: None,
        }
    }

    #[test]
    fn round_trips_status_headers_and_body() {
        let transport = ReqwestTransport::new().expect("transport");
        let (url, handle) = spawn_server(|mut stream| {
            let head = read_http_head(&mut stream);
            assert!(head.starts_with("POST /echo HTTP/1.1"), "{head}");
            assert!(head.to_ascii_lowercase().contains("x-test: ok"), "{head}");

            let body = b"hello world";
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nRetry-After: 3\r\n\r\n",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        });

        let req = HttpRequest {
            method: "POST".into(),
            url: format!("{url}/echo"),
            headers: vec![("x-test".into(), "ok".into())],
            body: Some(b"ping".to_vec()),
        };
        let resp = transport
            .send(req, 64, Duration::from_secs(5), &Signal::new())
            .expect("200 ok");

        assert_eq!(resp.status, 200);
        assert_eq!(resp.retry_after.as_deref(), Some("3"));
        assert_eq!(resp.body, b"hello world");
        handle.join().unwrap();
    }

    #[test]
    fn skips_body_on_non_2xx_and_redirects() {
        let transport = ReqwestTransport::new().expect("transport");
        let (url, handle) = spawn_server(|mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let reply = concat!(
                "HTTP/1.1 429 Too Many Requests\r\n",
                "Retry-After: 12\r\n",
                "Content-Length: 9\r\n\r\n",
                "slow down",
            );
            stream.write_all(reply.as_bytes()).unwrap();
        });

        let resp = transport
            .send(get_request(url), 64, Duration::from_secs(5), &Signal::new())
            .expect("429 response");
        assert_eq!(resp.status, 429);
        assert_eq!(resp.retry_after.as_deref(), Some("12"));
        assert!(resp.body.is_empty());
        handle.join().unwrap();

        let (redir_url, redir_handle) = spawn_server(|mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let reply = concat!(
                "HTTP/1.1 302 Found\r\n",
                "Location: http://127.0.0.1:1/never\r\n",
                "Content-Length: 0\r\n\r\n",
            );
            stream.write_all(reply.as_bytes()).unwrap();
        });

        let redir = transport
            .send(
                get_request(redir_url),
                64,
                Duration::from_secs(5),
                &Signal::new(),
            )
            .expect("302 not followed");
        assert_eq!(redir.status, 302);
        assert!(redir.body.is_empty());
        redir_handle.join().unwrap();
    }

    #[test]
    fn enforces_max_body_bytes() {
        let transport = ReqwestTransport::new().expect("transport");
        let (url_declared, first_handle) = spawn_server(|mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let reply = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n";
            drop(stream.write_all(reply.as_bytes()));
        });

        let err = transport
            .send(
                get_request(url_declared),
                16,
                Duration::from_secs(5),
                &Signal::new(),
            )
            .unwrap_err();
        assert_eq!(err, TransportError::TooLarge);
        first_handle.join().unwrap();

        let (url_chunked, second_handle) = spawn_server(|mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let reply = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Transfer-Encoding: chunked\r\n\r\n",
                "14\r\n01234567890123456789\r\n0\r\n\r\n",
            );
            drop(stream.write_all(reply.as_bytes()));
        });

        let err = transport
            .send(
                get_request(url_chunked),
                16,
                Duration::from_secs(5),
                &Signal::new(),
            )
            .unwrap_err();
        assert_eq!(err, TransportError::TooLarge);
        second_handle.join().unwrap();
    }

    #[test]
    fn rejects_aborted_signal_and_bad_method() {
        let transport = ReqwestTransport::new().expect("transport");

        let pre_aborted = Signal::new();
        pre_aborted.abort("cancelled");
        let err = transport
            .send(
                get_request("http://127.0.0.1:1".into()),
                64,
                Duration::from_secs(5),
                &pre_aborted,
            )
            .unwrap_err();
        assert_eq!(err, TransportError::Aborted);

        let bad_method = HttpRequest {
            method: "BAD METHOD".into(),
            url: "http://127.0.0.1:1".into(),
            headers: Vec::new(),
            body: None,
        };
        let err = transport
            .send(bad_method, 64, Duration::from_secs(5), &Signal::new())
            .unwrap_err();
        assert_eq!(err, TransportError::Failed);
    }

    #[test]
    fn cancels_in_flight_request() {
        let transport = ReqwestTransport::new().expect("transport");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let server_gate = Arc::clone(&gate);

        let (url, server_handle) = spawn_server(move |mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let (lock, condvar) = &*server_gate;
            let mut seen = lock.lock().unwrap();
            *seen = true;
            condvar.notify_all();
            drop(condvar.wait_timeout_while(seen, Duration::from_secs(5), |flag| *flag));
        });

        let signal = Signal::new();
        let aborter_signal = signal.clone();
        let aborter_gate = Arc::clone(&gate);
        let aborter = std::thread::spawn(move || {
            let (lock, condvar) = &*aborter_gate;
            let guard = lock.lock().unwrap();
            drop(condvar.wait_while(guard, |seen| !*seen));
            aborter_signal.abort("stop");
        });

        let err = transport
            .send(get_request(url), 64, Duration::from_secs(5), &signal)
            .unwrap_err();
        assert_eq!(err, TransportError::Aborted);

        let (lock, condvar) = &*gate;
        *lock.lock().unwrap() = false;
        condvar.notify_all();
        aborter.join().unwrap();
        server_handle.join().unwrap();
    }

    #[test]
    fn times_out_stalled_request() {
        let transport = ReqwestTransport::new().expect("transport");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let server_gate = Arc::clone(&gate);

        let (url, server_handle) = spawn_server(move |mut stream| {
            assert!(!read_http_head(&mut stream).is_empty());
            let (lock, condvar) = &*server_gate;
            let guard = lock.lock().unwrap();
            drop(condvar.wait_timeout_while(guard, Duration::from_secs(5), |done| !*done));
        });

        let err = transport
            .send(
                get_request(url),
                64,
                Duration::from_millis(50),
                &Signal::new(),
            )
            .unwrap_err();
        assert_eq!(err, TransportError::Timeout);

        let (lock, condvar) = &*gate;
        *lock.lock().unwrap() = true;
        condvar.notify_all();
        server_handle.join().unwrap();
    }
}
