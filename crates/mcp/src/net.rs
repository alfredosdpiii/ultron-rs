//! Blocking HTTP/1.1 client with TLS, proxy routing (`ai_types::net::ProxyEnv`), and incremental
//! streaming response bodies (including `Transfer-Encoding: chunked` for SSE streams).
//!
//! `proxy: Some(env)` uses exactly that `ProxyEnv` (undici's `EnvHttpProxyAgent` semantics) and
//! never consults this process's environment; `proxy: None` reads this process's environment.

use ai_types::net::{ProxyEnv, normalize_proxy_url};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use tls_crypto_shim::{TlsContext, TlsMode, TlsStream, min_version};
use ultron_http::codec::{self, ResponseParser};
use ultron_http::headers::HeaderMap;
use ultron_http::types::{Method, Request, Status};
use ultron_http::url::Url;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_REDIRECTS: usize = 5;
const READ_CHUNK_BYTES: usize = 8192;

enum Stream {
    Plain(TcpStream),
    Tls(TlsStream<TcpStream>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(socket) => socket.read(buf),
            Stream::Tls(tls) => tls.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(socket) => socket.write(buf),
            Stream::Tls(tls) => tls.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(socket) => socket.flush(),
            Stream::Tls(tls) => tls.flush(),
        }
    }
}

enum ChunkState {
    SizeLine,
    Data(usize),
    ChunkCrlf,
    Trailers,
    Done,
}

enum BodyReader {
    Empty,
    Fixed {
        stream: Stream,
        buffered: Vec<u8>,
        pos: usize,
        remaining: usize,
    },
    UntilClose {
        stream: Stream,
        buffered: Vec<u8>,
        pos: usize,
    },
    Chunked {
        stream: Stream,
        raw: Vec<u8>,
        state: ChunkState,
    },
}

fn find_crlf(bytes: &[u8]) -> Option<usize> {
    bytes.windows(2).position(|pair| pair == b"\r\n")
}

fn read_more(stream: &mut Stream, raw: &mut Vec<u8>) -> io::Result<usize> {
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    let count = stream.read(&mut chunk)?;
    raw.extend_from_slice(&chunk[..count]);
    Ok(count)
}

fn parse_chunk_size(line: &[u8]) -> io::Result<usize> {
    let text = std::str::from_utf8(line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 chunk size"))?;
    let hex = text.split(';').next().unwrap_or_default().trim();
    usize::from_str_radix(hex, 16)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"))
}

fn unexpected_eof(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, message)
}

fn step_chunk_size(stream: &mut Stream, raw: &mut Vec<u8>) -> io::Result<ChunkState> {
    loop {
        if let Some(pos) = find_crlf(raw) {
            let size = parse_chunk_size(&raw[..pos])?;
            raw.drain(..pos + 2);
            return Ok(if size == 0 {
                ChunkState::Trailers
            } else {
                ChunkState::Data(size)
            });
        }
        if read_more(stream, raw)? == 0 {
            return Err(unexpected_eof("EOF before chunk size"));
        }
    }
}

fn step_chunk_data(
    stream: &mut Stream,
    raw: &mut Vec<u8>,
    remaining: usize,
    out: &mut [u8],
) -> io::Result<(usize, ChunkState)> {
    while raw.is_empty() {
        if read_more(stream, raw)? == 0 {
            return Err(unexpected_eof("EOF inside chunk data"));
        }
    }
    let take = remaining.min(raw.len()).min(out.len());
    out[..take].copy_from_slice(&raw[..take]);
    raw.drain(..take);
    let next = if take == remaining {
        ChunkState::ChunkCrlf
    } else {
        ChunkState::Data(remaining - take)
    };
    Ok((take, next))
}

fn step_chunk_crlf(stream: &mut Stream, raw: &mut Vec<u8>) -> io::Result<ChunkState> {
    while raw.len() < 2 {
        if read_more(stream, raw)? == 0 {
            return Err(unexpected_eof("EOF before chunk CRLF"));
        }
    }
    if &raw[..2] != b"\r\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing CRLF after chunk",
        ));
    }
    raw.drain(..2);
    Ok(ChunkState::SizeLine)
}

fn step_chunk_trailers(stream: &mut Stream, raw: &mut Vec<u8>) -> io::Result<ChunkState> {
    loop {
        if let Some(pos) = find_crlf(raw) {
            raw.drain(..pos + 2);
            if pos == 0 {
                return Ok(ChunkState::Done);
            }
            continue;
        }
        if read_more(stream, raw)? == 0 {
            return Ok(ChunkState::Done);
        }
    }
}

fn read_chunked(
    stream: &mut Stream,
    raw: &mut Vec<u8>,
    state: &mut ChunkState,
    out: &mut [u8],
) -> io::Result<usize> {
    loop {
        match *state {
            ChunkState::Done => return Ok(0),
            ChunkState::SizeLine => *state = step_chunk_size(stream, raw)?,
            ChunkState::Data(remaining) => {
                let (take, next) = step_chunk_data(stream, raw, remaining, out)?;
                *state = next;
                return Ok(take);
            }
            ChunkState::ChunkCrlf => *state = step_chunk_crlf(stream, raw)?,
            ChunkState::Trailers => {
                *state = step_chunk_trailers(stream, raw)?;
                return Ok(0);
            }
        }
    }
}

fn read_fixed(
    stream: &mut Stream,
    buffered: &[u8],
    pos: &mut usize,
    remaining: &mut usize,
    out: &mut [u8],
) -> io::Result<usize> {
    if *remaining == 0 {
        return Ok(0);
    }
    if *pos < buffered.len() {
        let avail = (buffered.len() - *pos).min(*remaining).min(out.len());
        out[..avail].copy_from_slice(&buffered[*pos..*pos + avail]);
        *pos += avail;
        *remaining -= avail;
        return Ok(avail);
    }
    let limit = (*remaining).min(out.len());
    let count = stream.read(&mut out[..limit])?;
    *remaining -= count;
    Ok(count)
}

impl Read for BodyReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        match self {
            BodyReader::Empty => Ok(0),
            BodyReader::Fixed {
                stream,
                buffered,
                pos,
                remaining,
            } => read_fixed(stream, buffered, pos, remaining, out),
            BodyReader::UntilClose {
                stream,
                buffered,
                pos,
            } => {
                if *pos < buffered.len() {
                    let avail = (buffered.len() - *pos).min(out.len());
                    out[..avail].copy_from_slice(&buffered[*pos..*pos + avail]);
                    *pos += avail;
                    return Ok(avail);
                }
                stream.read(out)
            }
            BodyReader::Chunked { stream, raw, state } => read_chunked(stream, raw, state, out),
        }
    }
}

pub struct HttpResponse {
    status: u16,
    headers: HeaderMap,
    body: BodyReader,
}

impl HttpResponse {
    pub fn status(&self) -> u16 {
        self.status
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }

    pub fn bytes(mut self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        self.body.read_to_end(&mut out)?;
        Ok(out)
    }

    pub fn text(self) -> io::Result<String> {
        let raw = self.bytes()?;
        Ok(String::from_utf8_lossy(&raw).into_owned())
    }
}

impl Read for HttpResponse {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.body.read(buf)
    }
}

#[derive(Clone)]
pub struct HttpClient {
    proxy: Option<ProxyEnv>,
    timeout: Option<Duration>,
    tls_enabled: bool,
}

fn build_tls_context() -> Result<TlsContext, String> {
    let mut context =
        TlsContext::new(TlsMode::Client, min_version()).map_err(|error| error.detail)?;
    context
        .verify_server_certificates()
        .map_err(|error| error.detail)?;
    Ok(context)
}

impl HttpClient {
    pub fn new(proxy: Option<&ProxyEnv>, timeout: Option<Duration>) -> Result<Self, String> {
        let _ = build_tls_context()?;
        Ok(Self {
            proxy: proxy.cloned(),
            timeout,
            tls_enabled: true,
        })
    }

    pub fn plain(proxy: Option<&ProxyEnv>, timeout: Option<Duration>) -> Self {
        Self {
            proxy: proxy.cloned(),
            timeout,
            tls_enabled: false,
        }
    }

    pub fn send(
        &self,
        method: Method,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        timeout_override: Option<Duration>,
    ) -> Result<HttpResponse, String> {
        let timeout = timeout_override.or(self.timeout);
        let mut current = build_request(method, url, headers, body.unwrap_or_default())?;

        for _ in 0..=MAX_REDIRECTS {
            let response = self.send_once(&current, timeout)?;
            if !Status(response.status).is_redirect() {
                return Ok(response);
            }
            let location = response
                .header("location")
                .ok_or_else(|| "redirect without a location".to_string())?;
            current = redirect_request(&current, location, Status(response.status))?;
        }

        Err("too many redirects".into())
    }

    fn proxy_url_for(&self, target: &str) -> Option<String> {
        let env = match &self.proxy {
            Some(proxy) => proxy.clone(),
            None => ProxyEnv::from_process_env(),
        };
        if !env.is_set() {
            return None;
        }
        env.proxy_for_str(target).map(normalize_proxy_url)
    }

    fn open_stream(&self, request: &Request, timeout: Option<Duration>) -> Result<(Stream, bool), String> {
        let target_url = request.url.absolute();
        if let Some(proxy_str) = self.proxy_url_for(&target_url) {
            let proxy_url = Url::parse(&proxy_str).map_err(|error| error.detail)?;
            let socket = connect_tcp(&proxy_url.host, proxy_url.port, timeout)?;
            if !request.url.is_tls() {
                return Ok((Stream::Plain(socket), true));
            }
            let tunnel = open_connect_tunnel(socket, &request.url.host, request.url.port)?;
            return Ok((Stream::Tls(self.wrap_tls(tunnel)?), false));
        }

        let socket = connect_tcp(&request.url.host, request.url.port, timeout)?;
        if request.url.is_tls() {
            return Ok((Stream::Tls(self.wrap_tls(socket)?), false));
        }
        Ok((Stream::Plain(socket), false))
    }

    fn wrap_tls(&self, socket: TcpStream) -> Result<TlsStream<TcpStream>, String> {
        if !self.tls_enabled {
            return Err("TLS is not configured".to_string());
        }
        let context = build_tls_context()?;
        TlsStream::client_connect(&context, socket).map_err(|error| error.detail)
    }

    fn send_once(&self, request: &Request, timeout: Option<Duration>) -> Result<HttpResponse, String> {
        let (mut stream, absolute_form) = self.open_stream(request, timeout)?;
        let wire = if absolute_form {
            codec::write_proxy_request(request)
        } else {
            codec::write_request(request)
        };
        stream
            .write_all(&wire)
            .and_then(|()| stream.flush())
            .map_err(|error| error.to_string())?;

        let (head_block, leftover) = read_response_head(&mut stream)?;
        let (_, status, headers) =
            codec::parse_head(&head_block).map_err(|error| error.detail)?;
        let body = build_body_reader(stream, leftover, request.method == Method::Head, status, &headers)?;

        Ok(HttpResponse {
            status: status.0,
            headers,
            body,
        })
    }
}

fn build_request(
    method: Method,
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
) -> Result<Request, String> {
    let mut request = Request::build(method, url, body).map_err(|error| error.detail)?;
    for (name, _) in headers {
        request.headers.remove(name);
    }
    for (name, value) in headers {
        request.headers.append(name, value);
    }
    Ok(request)
}

fn connect_tcp(host: &str, port: u16, timeout: Option<Duration>) -> Result<TcpStream, String> {
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|error| error.to_string())?;
    let mut last_error = "no addresses resolved".to_string();
    for address in addresses {
        let attempt = match timeout {
            Some(limit) => TcpStream::connect_timeout(&address, limit),
            None => TcpStream::connect(address),
        };
        match attempt {
            Ok(socket) => {
                socket
                    .set_read_timeout(timeout)
                    .map_err(|error| error.to_string())?;
                socket
                    .set_write_timeout(timeout)
                    .map_err(|error| error.to_string())?;
                return Ok(socket);
            }
            Err(error) => last_error = error.to_string(),
        }
    }
    Err(last_error)
}

fn open_connect_tunnel(mut socket: TcpStream, host: &str, port: u16) -> Result<TcpStream, String> {
    let connect = codec::write_connect_request(host, port);
    socket
        .write_all(&connect)
        .and_then(|()| socket.flush())
        .map_err(|error| error.to_string())?;

    let mut parser = ResponseParser::new(true, MAX_HEADER_BYTES);
    let mut chunk = [0u8; 1024];
    let response = loop {
        if let Some(response) = parser.poll().map_err(|error| error.detail)? {
            break response;
        }
        let read = socket.read(&mut chunk).map_err(|error| error.to_string())?;
        if read == 0 {
            return Err("proxy closed before answering CONNECT".into());
        }
        parser.feed(&chunk[..read]);
    };

    if !(200..300).contains(&response.status.0) {
        return Err(format!("proxy refused the tunnel with {}", response.status.0));
    }
    Ok(socket)
}

fn read_response_head(stream: &mut Stream) -> Result<(Vec<u8>, Vec<u8>), String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    loop {
        if let Some((head, leftover)) = codec::take_header_block(&buffer) {
            return Ok((head.to_vec(), leftover.to_vec()));
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err("response headers exceeded limit".into());
        }
        let count = stream.read(&mut chunk).map_err(|error| error.to_string())?;
        if count == 0 {
            return Err("connection closed before response headers completed".into());
        }
        buffer.extend_from_slice(&chunk[..count]);
    }
}

fn build_body_reader(
    stream: Stream,
    leftover: Vec<u8>,
    head_only: bool,
    status: Status,
    headers: &HeaderMap,
) -> Result<BodyReader, String> {
    if head_only || status.forbids_body() {
        return Ok(BodyReader::Empty);
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"));
    if is_chunked {
        return Ok(BodyReader::Chunked {
            stream,
            raw: leftover,
            state: ChunkState::SizeLine,
        });
    }

    if let Some(length_str) = headers.get("content-length") {
        let length = length_str
            .trim()
            .parse::<usize>()
            .map_err(|_| "invalid content-length header".to_string())?;
        return Ok(BodyReader::Fixed {
            stream,
            buffered: leftover,
            pos: 0,
            remaining: length,
        });
    }

    Ok(BodyReader::UntilClose {
        stream,
        buffered: leftover,
        pos: 0,
    })
}

fn redirect_request(current: &Request, location: &str, status: Status) -> Result<Request, String> {
    let url = if location.contains("://") {
        Url::parse(location).map_err(|error| error.detail)?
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
        Url::parse(&joined).map_err(|error| error.detail)?
    };

    let method = match (status.0, &current.method) {
        (303, _) | (301 | 302, Method::Post) => Method::Get,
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
