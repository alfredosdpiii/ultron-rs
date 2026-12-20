//! The client side of the handshake: the client sends `hello`; the server's first message must be
//! its `hello` for the expected server ID, or a `hello_error`.

use std::fmt;
use std::io::{self, ErrorKind, Read, Write};

use crate::framing::{DEFAULT_MAX_FRAME_LENGTH, MAX_SERVER_FRAME_LENGTH};
use crate::message::{
    ClientMessage, PROTOCOL_VERSION, ProtocolError, ServerMessage, ServerMessageDecoder,
    encode_client_message,
};

#[derive(Debug)]
pub enum HelloError {
    /// The server's `hello_error`.
    Rejected(ProtocolError),
    /// The peer broke the protocol (`ProtocolValidationError`).
    Invalid(String),
    /// The transport ended before the server's hello.
    Closed,
    Io(io::Error),
}

impl fmt::Display for HelloError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HelloError::Rejected(error) => formatter.write_str(&error.message),
            HelloError::Invalid(message) => formatter.write_str(message),
            HelloError::Closed => formatter.write_str("Byte transport closed"),
            HelloError::Io(error) => error.fmt(formatter),
        }
    }
}

/// The server's messages after its hello: a connection decodes the rest of the stream with
/// `decoder`.
pub struct Connected {
    pub decoder: ServerMessageDecoder,
    pub queued: Vec<ServerMessage>,
}

pub fn client_hello() -> Vec<u8> {
    encode_client_message(
        &ClientMessage::Hello {
            version: PROTOCOL_VERSION,
        },
        DEFAULT_MAX_FRAME_LENGTH,
    )
    .expect("a hello frame encodes")
}

fn read_first_batch(
    read: &mut dyn Read,
    decoder: &mut ServerMessageDecoder,
) -> Result<Vec<ServerMessage>, HelloError> {
    let mut buffer = vec![0u8; 64 * 1024];
    let mut queued = Vec::new();
    while queued.is_empty() {
        let count = match read.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(HelloError::Io(error)),
        };
        if count == 0 {
            return Err(match decoder.end() {
                Err(error) => HelloError::Invalid(error.0),
                Ok(()) => HelloError::Closed,
            });
        }
        queued = decoder
            .push(&buffer[..count])
            .map_err(|error| HelloError::Invalid(error.0))?;
    }
    Ok(queued)
}

fn verify_server_hello(first: ServerMessage, server_id: &str) -> Result<(), HelloError> {
    match first {
        ServerMessage::HelloError { error } => Err(HelloError::Rejected(error)),
        ServerMessage::Hello { server_id: id, .. } if id == server_id => Ok(()),
        ServerMessage::Hello { server_id: id, .. } => Err(HelloError::Invalid(format!(
            "Connected server {id:?} does not match {server_id:?}"
        ))),
        _ => Err(HelloError::Invalid(
            "Expected server hello as first message".into(),
        )),
    }
}

/// Wait on `read` for the server's answer to a client hello already sent: its hello for
/// `server_id`.
pub fn read_hello(read: &mut dyn Read, server_id: &str) -> Result<Connected, HelloError> {
    let mut decoder = ServerMessageDecoder::new(MAX_SERVER_FRAME_LENGTH).unwrap_or_default();
    let mut queued = read_first_batch(read, &mut decoder)?;
    verify_server_hello(queued.remove(0), server_id)?;
    Ok(Connected { decoder, queued })
}

pub fn hello<S: Read + Write>(stream: &mut S, server_id: &str) -> Result<Connected, HelloError> {
    stream.write_all(&client_hello()).map_err(HelloError::Io)?;
    read_hello(stream, server_id)
}
