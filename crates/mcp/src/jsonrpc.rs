//! JSON-RPC 2.0 message checks and the client's errors (`protocol/jsonrpc.ts`).

use std::fmt;
use ultron_json::{JsonMap, JsonValue};

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A JSON-RPC error response, or a malformed result (`McpError`).
    Mcp {
        code: i64,
        message: String,
        data: Option<JsonValue>,
    },
    /// An HTTP transport failure: its TypeScript class, the response status (0 for a network
    /// failure) and body.
    Http {
        kind: HttpErrorKind,
        status: u16,
        message: String,
        body: String,
    },
    /// `McpConnectionClosedError`.
    ConnectionClosed(String),
    /// `McpTimeoutError`, in milliseconds.
    Timeout(u64),
    /// `McpAbortError` (name `AbortError`).
    Aborted,
    /// Any other failure (`Error`).
    Other(String),
}

/// What an HTTP failure was, as the TypeScript error class names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpErrorKind {
    /// fetch's `TypeError`: the request never got a response.
    Network,
    /// `McpHttpError`: a status the transport does not handle.
    Status,
    /// `McpAuthRequiredError`: 401.
    AuthRequired,
    /// `McpOAuthAuthorizationRequiredError`: the OAuth provider needs the user to sign in.
    OAuthAuthorizationRequired,
    /// `McpSessionExpiredError`: 404 for a session the server no longer knows.
    SessionExpired,
}

impl HttpErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            HttpErrorKind::Network => "TypeError",
            HttpErrorKind::Status => "McpHttpError",
            HttpErrorKind::AuthRequired => "McpAuthRequiredError",
            HttpErrorKind::OAuthAuthorizationRequired => "McpOAuthAuthorizationRequiredError",
            HttpErrorKind::SessionExpired => "McpSessionExpiredError",
        }
    }
}

impl Error {
    pub fn mcp(code: i64, message: impl Into<String>) -> Self {
        Error::Mcp {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Error::mcp(INVALID_REQUEST, message)
    }

    pub fn closed() -> Self {
        Error::ConnectionClosed("MCP connection closed".into())
    }

    /// The TypeScript error class name.
    pub fn name(&self) -> &'static str {
        match self {
            Error::Mcp { .. } | Error::Http { .. } => "McpError",
            Error::ConnectionClosed(_) => "McpConnectionClosedError",
            Error::Timeout(_) => "McpTimeoutError",
            Error::Aborted => "AbortError",
            Error::Other(_) => "Error",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Mcp { message, .. }
            | Error::Http { message, .. }
            | Error::ConnectionClosed(message)
            | Error::Other(message) => formatter.write_str(message),
            Error::Timeout(millis) => write!(formatter, "MCP request timed out after {millis}ms"),
            Error::Aborted => formatter.write_str("MCP request aborted"),
        }
    }
}

impl std::error::Error for Error {}

pub fn is_id(value: &JsonValue) -> bool {
    value.is_string() || value.as_f64().is_some_and(f64::is_finite)
}

fn jsonrpc_object(message: &JsonValue) -> Option<&JsonMap> {
    message
        .as_object()
        .filter(|map| map.get("jsonrpc").and_then(JsonValue::as_str) == Some("2.0"))
}

pub fn is_request(message: &JsonValue) -> bool {
    jsonrpc_object(message).is_some_and(|map| {
        map.get("id").is_some_and(is_id) && map.get("method").is_some_and(JsonValue::is_string)
    })
}

pub fn is_notification(message: &JsonValue) -> bool {
    jsonrpc_object(message).is_some_and(|map| {
        !map.contains_key("id") && map.get("method").is_some_and(JsonValue::is_string)
    })
}

pub fn is_response(message: &JsonValue) -> bool {
    let Some(map) = jsonrpc_object(message) else {
        return false;
    };
    if !map.get("id").is_some_and(is_id) {
        return false;
    }
    if map.contains_key("result") {
        return !map.contains_key("error");
    }
    map.get("error")
        .and_then(JsonValue::as_object)
        .is_some_and(|error| {
            error.get("code").is_some_and(JsonValue::is_number)
                && error.get("message").is_some_and(JsonValue::is_string)
        })
}

/// Accepts a request, notification or response; anything else is an invalid-request `McpError`.
pub fn parse_message(value: JsonValue) -> Result<JsonValue, Error> {
    if is_request(&value) || is_notification(&value) || is_response(&value) {
        Ok(value)
    } else {
        Err(Error::invalid("Invalid JSON-RPC message"))
    }
}

/// `String(id)` as JavaScript prints a JSON-RPC id.
pub fn id_text(id: &JsonValue) -> String {
    match id {
        JsonValue::String(text) => text.clone(),
        other => other.to_string(),
    }
}
