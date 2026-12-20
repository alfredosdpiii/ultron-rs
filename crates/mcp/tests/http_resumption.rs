//! Streamable HTTP stream resumption (`transports/streamable-http.ts` `consumeResponseStream`,
//! `runGetStream`, `openSseStream`), ported from `packages/mcp/test/streamable-http.test.ts`.

use crate::common::json_obj;
use mcp::http::{HttpOptions, HttpTransport};
use mcp::{Client, ClientOptions, RequestOptions, Transport};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;
use ultron_json::{JsonMap, JsonValue};

/// Only a hang guard: every awaited event is due at once.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// One request the server saw.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    last_event_id: Option<String>,
    message: JsonValue,
}

type Handler = dyn Fn(&Seen, usize) -> String + Send + Sync;

fn handle_http_connection(
    mut stream: std::net::TcpStream,
    handler: &Arc<Handler>,
    shared: &Arc<Mutex<Vec<Seen>>>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let method = line
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();

    let (mut length, mut last_event_id) = (0, None);
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() || header.trim().is_empty() {
            break;
        }
        let Some((key, val)) = header.split_once(':') else {
            continue;
        };
        let (key, val) = (key.trim().to_ascii_lowercase(), val.trim().to_string());
        if key == "content-length" {
            length = val.parse().unwrap();
        } else if key == "last-event-id" {
            last_event_id = Some(val);
        }
    }

    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let message = std::str::from_utf8(&body)
        .ok()
        .and_then(|text| ultron_json::parse(text).ok())
        .unwrap_or(JsonValue::Null);
    let request = Seen {
        method,
        last_event_id,
        message,
    };
    let count = {
        let mut list = shared.lock().unwrap();
        list.push(request.clone());
        list.len() - 1
    };
    let _ = stream.write_all(handler(&request, count).as_bytes());
}

/// A loopback server: `handler` gets each request (and how many came before it) and returns the
/// raw response.
fn server(handler: Arc<Handler>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let shared = seen.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let handler = handler.clone();
            let shared = shared.clone();
            std::thread::spawn(move || handle_http_connection(stream, &handler, &shared));
        }
    });

    (format!("http://127.0.0.1:{port}/mcp"), seen)
}

fn reply(status: &str, content_type: &str, extra: &str, body: &str) -> String {
    format!(
        concat!(
            "HTTP/1.1 {status}\r\n",
            "content-type: {content_type}\r\n",
            "{extra}content-length: {len}\r\n",
            "connection: close\r\n\r\n{body}",
        ),
        status = status,
        content_type = content_type,
        extra = extra,
        len = body.len(),
        body = body,
    )
}

fn init_response_body(id: JsonValue) -> String {
    let server_info = json_obj([
        ("name", JsonValue::from("http-fixture")),
        ("version", JsonValue::from("1.0.0")),
    ]);
    let result = json_obj([
        ("protocolVersion", JsonValue::from("2025-06-18")),
        (
            "capabilities",
            json_obj([("tools", JsonValue::Object(JsonMap::new()))]),
        ),
        ("serverInfo", server_info),
    ]);
    json_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id),
        ("result", result),
    ])
    .to_string()
}

/// `protocolHandler`: initialize (with a session id), notifications (202), DELETE, and 405 for
/// GET; `None` for a request the test answers itself.
fn protocol(request: &Seen) -> Option<String> {
    match request.method.as_str() {
        "GET" => Some(reply("405 Method Not Allowed", "text/plain", "", "")),
        "DELETE" => Some(reply("200 OK", "text/plain", "", "")),
        _ if request.message.get("id").is_none() => {
            Some(reply("202 Accepted", "text/plain", "", ""))
        }
        _ if request.message.get("method").and_then(JsonValue::as_str) == Some("initialize") => {
            let id = request.message.get("id").cloned().unwrap_or(JsonValue::Null);
            Some(reply(
                "200 OK",
                "application/json",
                "mcp-session-id: session-1\r\n",
                &init_response_body(id),
            ))
        }
        _ => None,
    }
}

fn connect(url: &str, options: HttpOptions) -> (Client, Arc<Mutex<Vec<String>>>) {
    let transport = Arc::new(HttpTransport::new(HttpOptions {
        url: url.into(),
        ..options
    }));
    let client = Client::new(ClientOptions {
        name: "http-test".into(),
        version: "1.0.0".into(),
        ..ClientOptions::default()
    });
    let errors = Arc::new(Mutex::new(Vec::new()));
    let sink = errors.clone();
    client.on_error(move |err| sink.lock().unwrap().push(err.to_string()));
    client.connect(transport as Arc<dyn Transport>).unwrap();
    (client, errors)
}

fn call(client: &Client) -> Result<JsonValue, mcp::Error> {
    client.call_tool(
        "echo",
        Some(JsonValue::Object(JsonMap::new())),
        RequestOptions {
            timeout: Some(HANG_GUARD),
            ..RequestOptions::default()
        },
    )
}

fn resumed_text_result() -> JsonValue {
    let block = json_obj([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from("resumed")),
    ]);
    json_obj([("content", JsonValue::Array(vec![block]))])
}

#[test]
fn resumes_closed_response_stream() {
    let (url, seen) = server(Arc::new(|request: &Seen, _| {
        if request.method == "GET" && request.last_event_id.is_some() {
            let answer = json_obj([
                ("jsonrpc", JsonValue::from("2.0")),
                ("id", JsonValue::from(2)),
                ("result", resumed_text_result()),
            ]);
            return reply(
                "200 OK",
                "text/event-stream",
                "",
                &format!("id: 2\ndata: {answer}\n\n"),
            );
        }
        if let Some(response) = protocol(request) {
            return response;
        }
        reply(
            "200 OK",
            "text/event-stream",
            "",
            "id: 1\nretry: 5\ndata:\n\n",
        )
    }));

    let (client, errors) = connect(
        &url,
        HttpOptions {
            open_get_stream: Some(false),
            reconnect_initial_delay: Some(Duration::from_secs(3600)),
            reconnect_max_delay: Some(Duration::from_secs(3600)),
            ..HttpOptions::default()
        },
    );
    assert_eq!(call(&client).unwrap(), resumed_text_result());
    let resumes: Vec<Option<String>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|req| req.method == "GET")
        .map(|req| req.last_event_id.clone())
        .collect();
    assert_eq!(resumes, [Some("1".to_string())]);
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    client.close();
}

#[test]
fn stream_without_ids_fails_fast() {
    let (url, seen) = server(Arc::new(|request: &Seen, _| {
        protocol(request)
            .unwrap_or_else(|| reply("200 OK", "text/event-stream", "", ": nothing here\n\n"))
    }));
    let (client, _) = connect(
        &url,
        HttpOptions {
            open_get_stream: Some(false),
            ..HttpOptions::default()
        },
    );
    let error = call(&client).unwrap_err();
    assert_eq!(
        error.to_string(),
        "MCP response stream failed: stream ended without a response"
    );
    assert!(seen.lock().unwrap().iter().all(|req| req.method != "GET"));
    client.close();
}

#[test]
fn resumption_stops_at_max_retries() {
    let (url, seen) = server(Arc::new(|request: &Seen, _| {
        if request.method == "GET" {
            return reply("503 Service Unavailable", "text/plain", "", "busy");
        }
        protocol(request)
            .unwrap_or_else(|| reply("200 OK", "text/event-stream", "", "id: 9\ndata:\n\n"))
    }));
    let (client, _) = connect(
        &url,
        HttpOptions {
            open_get_stream: Some(false),
            reconnect_initial_delay: Some(Duration::from_millis(1)),
            reconnect_max_retries: Some(3),
            ..HttpOptions::default()
        },
    );
    let error = call(&client).unwrap_err();
    assert_eq!(
        error.to_string(),
        "MCP response stream failed: MCP HTTP request failed with status 503: busy"
    );
    let resumes: Vec<Option<String>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|req| req.method == "GET")
        .map(|req| req.last_event_id.clone())
        .collect();
    assert_eq!(resumes, vec![Some("9".to_string()); 3]);
    client.close();
}

#[test]
fn resumption_stops_on_400() {
    let (url, seen) = server(Arc::new(|request: &Seen, _| {
        if request.method == "GET" {
            return reply("400 Bad Request", "text/plain", "", "nope");
        }
        protocol(request)
            .unwrap_or_else(|| reply("200 OK", "text/event-stream", "", "id: 3\ndata:\n\n"))
    }));
    let (client, _) = connect(
        &url,
        HttpOptions {
            open_get_stream: Some(false),
            reconnect_initial_delay: Some(Duration::from_millis(1)),
            ..HttpOptions::default()
        },
    );
    let error = call(&client).unwrap_err();
    assert_eq!(
        error.to_string(),
        "MCP response stream failed: MCP HTTP request failed with status 400: nope"
    );
    assert_eq!(
        seen.lock()
            .unwrap()
            .iter()
            .filter(|req| req.method == "GET")
            .count(),
        1
    );
    client.close();
}

#[test]
fn get_stream_reconnects_with_retry() {
    let (url, seen) = server(Arc::new(|request: &Seen, _| {
        if request.method != "GET" {
            return protocol(request).unwrap();
        }
        let notification = json_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("notifications/tools/list_changed")),
        ]);
        match request.last_event_id {
            None => reply(
                "200 OK",
                "text/event-stream",
                "",
                &format!("retry: 5\nid: g1\ndata: {notification}\n\n"),
            ),
            Some(_) => reply(
                "200 OK",
                "text/event-stream",
                "",
                &format!("id: g2\ndata: {notification}\n\n"),
            ),
        }
    }));

    let client = Client::new(ClientOptions {
        name: "http-test".into(),
        version: "1.0.0".into(),
        ..ClientOptions::default()
    });
    let (tx, rx) = mpsc::channel();
    client.on_notification("notifications/tools/list_changed", move |_| {
        let _ = tx.send(());
    });
    let transport = Arc::new(HttpTransport::new(HttpOptions {
        url,
        reconnect_initial_delay: Some(Duration::from_secs(3600)),
        reconnect_max_delay: Some(Duration::from_secs(3600)),
        ..HttpOptions::default()
    }));
    client.connect(transport as Arc<dyn Transport>).unwrap();
    rx.recv_timeout(HANG_GUARD).unwrap();
    rx.recv_timeout(HANG_GUARD).unwrap();

    let ids: Vec<Option<String>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|req| req.method == "GET")
        .map(|req| req.last_event_id.clone())
        .take(2)
        .collect();
    assert_eq!(ids, [None, Some("g1".to_string())]);
    client.close();
}
