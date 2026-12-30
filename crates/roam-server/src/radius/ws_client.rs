//! Minimal RFC 6455 WebSocket client over Tokio `TcpStream` for local/gateway Radius relay links.

use crate::radius::account::RadiusError;
use crate::radius::relay::RADIUS_HOST_SUBPROTOCOL;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use ring::digest::{Context as DigestContext, SHA1_FOR_LEGACY_USE_ONLY};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const WS_ACCEPT_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const ACCEPT_HEADER_KEY: &str = "sec-websocket-accept";
const MAX_FRAME_PAYLOAD: usize = 1024 * 1024;
const MAX_UPGRADE_HEADER_BYTES: usize = 16 * 1024;

pub struct ParsedWsEndpoint {
    pub host_port: String,
    pub path: String,
}

pub fn parse_plain_ws_endpoint(ws_url: &str) -> Result<ParsedWsEndpoint, RadiusError> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or_else(|| RadiusError::InvalidState(format!("expected ws:// URL for relay transport: {ws_url}")))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err(RadiusError::InvalidState("empty relay host".to_owned()));
    }
    Ok(ParsedWsEndpoint {
        host_port: host_port.to_owned(),
        path: path.to_owned(),
    })
}

pub fn compute_ws_accept(sec_key: &str) -> String {
    let mut ctx = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(sec_key.as_bytes());
    ctx.update(WS_ACCEPT_GUID.as_bytes());
    BASE64_STANDARD.encode(ctx.finish().as_ref())
}

pub struct RelayWsClient {
    stream: TcpStream,
    read_buf: Vec<u8>,
    pub response_headers: BTreeMap<String, String>,
}

impl RelayWsClient {
    pub async fn connect(ws_url: &str, bearer_token: &str) -> Result<Self, RadiusError> {
        let ep = parse_plain_ws_endpoint(ws_url)?;
        let mut stream = TcpStream::connect(&ep.host_port)
            .await
            .map_err(|e| RadiusError::InvalidState(format!("relay tcp connect failed: {e}")))?;
        let mut key_bytes = [0u8; 16];
        getrandom::fill(&mut key_bytes).map_err(|e| RadiusError::CryptoFailed(e.to_string()))?;
        let sec_key = BASE64_STANDARD.encode(key_bytes);
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {sec_key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: {sub}\r\nAuthorization: Bearer {bearer_token}\r\n\r\n",
            path = ep.path,
            host = ep.host_port,
            sub = RADIUS_HOST_SUBPROTOCOL,
        );
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| RadiusError::InvalidState(format!("relay upgrade write failed: {e}")))?;

        let (response_headers, read_buf) = read_upgrade_response(&mut stream, &sec_key).await?;
        Ok(Self {
            stream,
            read_buf,
            response_headers,
        })
    }

    pub async fn send_text(&mut self, text: &str) -> Result<(), RadiusError> {
        write_client_ws_frame(&mut self.stream, 0x1, text.as_bytes()).await
    }

    pub async fn send_pong(&mut self, payload: &[u8]) -> Result<(), RadiusError> {
        write_client_ws_frame(&mut self.stream, 0xA, payload).await
    }

    pub async fn send_close(&mut self) -> Result<(), RadiusError> {
        write_client_ws_frame(&mut self.stream, 0x8, &1000_u16.to_be_bytes()).await
    }

    pub async fn recv_frame(&mut self) -> Result<Option<(u8, Vec<u8>)>, RadiusError> {
        let Some(hdr) = read_exact_buffered(&mut self.stream, &mut self.read_buf, 2).await? else {
            return Ok(None);
        };
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let payload_len = read_frame_len(&mut self.stream, &mut self.read_buf, hdr[1] & 0x7f).await?;
        let Some(payload_len) = payload_len else {
            return Ok(None);
        };
        let mask = if masked {
            let Some(m) = read_exact_buffered(&mut self.stream, &mut self.read_buf, 4).await? else {
                return Ok(None);
            };
            Some([m[0], m[1], m[2], m[3]])
        } else {
            None
        };
        let Some(mut payload) = read_exact_buffered(&mut self.stream, &mut self.read_buf, payload_len).await? else {
            return Ok(None);
        };
        if let Some(m) = mask {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        Ok(Some((opcode, payload)))
    }
}

async fn read_frame_len(stream: &mut TcpStream, buf: &mut Vec<u8>, len_code: u8) -> Result<Option<usize>, RadiusError> {
    let payload_len = match len_code {
        0..=125 => usize::from(len_code),
        126 => {
            let Some(ext) = read_exact_buffered(stream, buf, 2).await? else {
                return Ok(None);
            };
            usize::from(u16::from_be_bytes([ext[0], ext[1]]))
        }
        127 => {
            let Some(ext) = read_exact_buffered(stream, buf, 8).await? else {
                return Ok(None);
            };
            let raw = u64::from_be_bytes([ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7]]);
            usize::try_from(raw).map_err(|_| RadiusError::InvalidState("relay frame length overflow".to_owned()))?
        }
        _ => return Err(RadiusError::InvalidState("invalid ws frame length".to_owned())),
    };
    if payload_len > MAX_FRAME_PAYLOAD {
        return Err(RadiusError::InvalidState("relay frame exceeds max size".to_owned()));
    }
    Ok(Some(payload_len))
}

async fn read_upgrade_response(
    stream: &mut TcpStream,
    sec_key: &str,
) -> Result<(BTreeMap<String, String>, Vec<u8>), RadiusError> {
    let mut buf = Vec::with_capacity(512);
    let mut tmp = [0u8; 512];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| RadiusError::InvalidState(format!("relay upgrade read failed: {e}")))?;
        if n == 0 {
            return Err(RadiusError::RelayClosed);
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_UPGRADE_HEADER_BYTES {
            return Err(RadiusError::InvalidState("relay upgrade header too large".to_owned()));
        }
    };
    let headers = parse_upgrade_headers(&buf[..header_end], sec_key)?;
    Ok((headers, buf[header_end + 4..].to_vec()))
}

fn parse_upgrade_headers(raw: &[u8], sec_key: &str) -> Result<BTreeMap<String, String>, RadiusError> {
    let head = String::from_utf8_lossy(raw);
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    if !status_line.contains(" 101 ") {
        return Err(RadiusError::InvalidState(format!(
            "relay upgrade rejected: {status_line}"
        )));
    }
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let expected = compute_ws_accept(sec_key);
    if headers.get(ACCEPT_HEADER_KEY).map(String::as_str) != Some(expected.as_str()) {
        return Err(RadiusError::InvalidState(
            "relay WebSocket accept header mismatch".to_owned(),
        ));
    }
    Ok(headers)
}

async fn write_client_ws_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> Result<(), RadiusError> {
    let mut mask = [0u8; 4];
    getrandom::fill(&mut mask).map_err(|e| RadiusError::CryptoFailed(e.to_string()))?;
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (idx, &byte) in payload.iter().enumerate() {
        frame.push(byte ^ mask[idx % 4]);
    }
    stream
        .write_all(&frame)
        .await
        .map_err(|e| RadiusError::InvalidState(format!("relay frame write failed: {e}")))
}

async fn read_exact_buffered(
    stream: &mut TcpStream,
    buf: &mut Vec<u8>,
    needed: usize,
) -> Result<Option<Vec<u8>>, RadiusError> {
    let mut tmp = [0u8; 1024];
    while buf.len() < needed {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| RadiusError::InvalidState(format!("relay frame read failed: {e}")))?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    Ok(Some(buf.drain(..needed).collect()))
}
