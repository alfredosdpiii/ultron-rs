use crate::wire::codec_error::{ChordErrorCode, ChordErrorReason, WireCodecError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub const BRIDGE_CHANNEL: &str = "pi.html-widgets";
pub const WIDGET_BYTES_MAX: usize = 2 * 1024 * 1024;
pub const EDITS_MAX: usize = 100;
pub const ERROR_MAX: usize = 2_000;
pub const ERRORS_MAX: usize = 20;
pub const RUN_CODE_MAX: usize = 256 * 1024;
pub const RUN_VALUE_MAX: usize = 1024 * 1024;
pub const SEND_MAX: usize = 64 * 1024;
pub const STATE_BYTES_MAX: usize = 1024 * 1024;
pub const STATE_OPS_MAX: usize = 4_096;
pub const PRESENCE_MAX: usize = 4 * 1024;
pub const ID_MAX: usize = 64;

const DOWNLOAD_NAME_BYTES_MAX: usize = 200;
const DOWNLOAD_EXTENSION_MAX: usize = 17;
const DOWNLOAD_TEXT_MAX: usize = 4_096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Console,
    Uncaught,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorReport {
    pub kind: ErrorKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FrameAnswer {
    Ok {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        json: Option<String>,
    },
    Err {
        id: String,
        ok: bool,
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum BridgeMessage {
    Ready,
    Error {
        report: ErrorReport,
    },
    Answer {
        answer: FrameAnswer,
    },
    Send {
        id: String,
        json: String,
    },
    Change {
        id: String,
        ops: Vec<Value>,
    },
    PresenceSet {
        json: String,
    },
    Download {
        id: String,
        name: String,
        mime: String,
        size: u64,
    },
}

pub type BridgeCall = BridgeMessage;

pub fn parse_bridge_message(data: &Value) -> Result<BridgeMessage, WireCodecError> {
    let Some(obj) = data.as_object() else {
        return Err(bridge_err("bridge message must be a JSON object"));
    };
    if obj.get("channel").and_then(Value::as_str) != Some(BRIDGE_CHANNEL) {
        return Err(bridge_err("missing or mismatched bridge channel"));
    }
    let Some(kind) = obj.get("kind").and_then(Value::as_str) else {
        return Err(bridge_err("bridge message missing string kind"));
    };
    match kind {
        "ready" => Ok(BridgeMessage::Ready),
        "error" => parse_error(obj),
        "answer" => parse_answer(obj),
        "send" => parse_send(obj),
        "change" => parse_change(obj),
        "presence-set" => parse_presence_set(obj),
        "download" => parse_download(obj),
        other => Err(bridge_err(&format!("unknown bridge message kind '{other}'"))),
    }
}

fn parse_error(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let Some(text) = obj.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(bridge_err("bridge error requires non-empty string text"));
    };
    let kind = match obj.get("source").and_then(Value::as_str) {
        Some("console") => ErrorKind::Console,
        Some("blocked") => ErrorKind::Blocked,
        _ => ErrorKind::Uncaught,
    };
    Ok(BridgeMessage::Error {
        report: ErrorReport {
            kind,
            text: truncate_utf16(text, ERROR_MAX),
        },
    })
}

fn parse_answer(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let id = parse_id(obj.get("id"))?;
    let Some(ok) = obj.get("ok").and_then(Value::as_bool) else {
        return Err(bridge_err("bridge answer requires boolean ok"));
    };
    if !ok {
        let error = obj
            .get("error")
            .and_then(Value::as_str)
            .map_or_default(|s| truncate_utf16(s, ERROR_MAX));
        return Ok(BridgeMessage::Answer {
            answer: FrameAnswer::Err { id, ok: false, error },
        });
    }
    match obj.get("json") {
        None => Ok(BridgeMessage::Answer {
            answer: FrameAnswer::Ok {
                id,
                ok: true,
                json: None,
            },
        }),
        Some(Value::String(json)) => {
            let units = utf16_len(json);
            if units > RUN_VALUE_MAX {
                let error = format!("The value is {units} characters of JSON; at most {RUN_VALUE_MAX}");
                return Ok(BridgeMessage::Answer {
                    answer: FrameAnswer::Err { id, ok: false, error },
                });
            }
            Ok(BridgeMessage::Answer {
                answer: FrameAnswer::Ok {
                    id,
                    ok: true,
                    json: Some(json.clone()),
                },
            })
        }
        Some(_) => Err(bridge_err("bridge answer json must be a string when present")),
    }
}

fn parse_send(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let id = parse_id(obj.get("id"))?;
    let Some(json) = obj.get("json").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(bridge_err("bridge send requires non-empty string json"));
    };
    if utf16_len(json) > SEND_MAX {
        return Err(WireCodecError::new(
            ChordErrorCode::TooLarge,
            Some(ChordErrorReason::Part),
            "invalid_bridge_message",
            format!("bridge send payload exceeds SEND_MAX ({SEND_MAX})"),
        ));
    }
    Ok(BridgeMessage::Send {
        id,
        json: json.to_owned(),
    })
}

fn parse_change(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let id = parse_id(obj.get("id"))?;
    let Some(ops) = obj.get("ops").and_then(Value::as_array) else {
        return Err(bridge_err("bridge change requires array ops"));
    };
    if ops.is_empty() || ops.len() > STATE_OPS_MAX {
        return Err(bridge_err(&format!(
            "bridge change ops length must be in 1..={STATE_OPS_MAX}"
        )));
    }
    Ok(BridgeMessage::Change { id, ops: ops.clone() })
}

fn parse_presence_set(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let Some(json) = obj.get("json").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(bridge_err("bridge presence-set requires non-empty string json"));
    };
    if utf16_len(json) > PRESENCE_MAX {
        return Err(WireCodecError::new(
            ChordErrorCode::TooLarge,
            Some(ChordErrorReason::Part),
            "invalid_bridge_message",
            format!("bridge presence-set exceeds PRESENCE_MAX ({PRESENCE_MAX})"),
        ));
    }
    Ok(BridgeMessage::PresenceSet { json: json.to_owned() })
}

fn parse_download(obj: &Map<String, Value>) -> Result<BridgeMessage, WireCodecError> {
    let id = parse_id(obj.get("id"))?;
    let Some(raw_name) = obj.get("name").and_then(Value::as_str) else {
        return Err(bridge_err("bridge download requires string name"));
    };
    let Some(mime) = obj.get("mime").and_then(Value::as_str) else {
        return Err(bridge_err("bridge download requires string mime"));
    };
    let Some(size) = obj.get("size").and_then(Value::as_u64) else {
        return Err(bridge_err("bridge download requires non-negative integer size"));
    };
    Ok(BridgeMessage::Download {
        id,
        name: download_name(raw_name),
        mime: mime.to_owned(),
        size,
    })
}

fn parse_id(value: Option<&Value>) -> Result<String, WireCodecError> {
    let Some(id) = value.and_then(Value::as_str) else {
        return Err(bridge_err("bridge message id must be a string"));
    };
    let units = utf16_len(id);
    if id.is_empty() || units > ID_MAX {
        return Err(bridge_err(&format!("bridge message id length must be in 1..={ID_MAX}")));
    }
    Ok(id.to_owned())
}

pub fn within_send(json: &str) -> bool {
    utf16_len(json) <= SEND_MAX
}

/// Sanitizes a widget download filename identically to upstream `html-widgets/download-name.ts`.
pub fn download_name(text: &str) -> String {
    let clipped = truncate_utf16(text, DOWNLOAD_TEXT_MAX);
    let cleaned = sanitize_filename_chars(&clipped);
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() {
        return "download".to_owned();
    }
    fit_download_name_bytes(trimmed)
}

fn sanitize_filename_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pending_space = false;
    for ch in input.chars().filter(|&c| !is_format_char(c)) {
        if ch.is_whitespace() || ch.is_control() {
            pending_space |= ch.is_whitespace();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(map_unsafe_filename_char(ch));
    }
    if pending_space {
        out.push(' ');
    }
    out
}

fn map_unsafe_filename_char(ch: char) -> char {
    match ch {
        '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
        other => other,
    }
}

fn fit_download_name_bytes(name: &str) -> String {
    let ext = match name.rfind('.') {
        Some(dot) if dot > 0 && utf16_len(&name[dot..]) <= DOWNLOAD_EXTENSION_MAX => &name[dot..],
        _ => "",
    };
    let stem = &name[..name.len() - ext.len()];
    let mut room = DOWNLOAD_NAME_BYTES_MAX.saturating_sub(ext.len());
    let mut base = String::new();
    for ch in stem.chars() {
        let len = ch.len_utf8();
        if len > room {
            break;
        }
        room -= len;
        base.push(ch);
    }
    format!("{}{ext}", base.trim_end())
}

fn is_format_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00ad | 0x061c | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e | 0x2060..=0x206f | 0xfeff | 0xfff9..=0xfffb
    )
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn truncate_utf16(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = units + ch.len_utf16();
        if next > max_units {
            break;
        }
        units = next;
        end = idx + ch.len_utf8();
    }
    s[..end].to_owned()
}

fn bridge_err(message: &str) -> WireCodecError {
    WireCodecError::new(
        ChordErrorCode::Invalid,
        Some(ChordErrorReason::Args),
        "invalid_bridge_message",
        message,
    )
}
