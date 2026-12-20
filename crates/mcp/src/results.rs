//! MCP tool results and resources for the REPL (`extensions/mcp/tools.ts`,
//! `extensions/mcp/resources.ts`): binary resources are saved to files, resource links name
//! `mcp.read`, MCP App resources are hidden from listings.

use crate::content::to_llm_content;
use crate::json_object;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use ultron_encoding::Url;
use ultron_json::{JsonMap, JsonValue};

/// Saves a binary resource and returns the file path. The extension includes the dot, for example
/// `.bin`.
pub type OutputSaver<'a> = &'a dyn Fn(&[u8], &str) -> Result<String, String>;

/// Writes `data` to `<tmp>/ultron-mcp-<16 hex><extension>`, readable only by the user (results
/// can carry private data).
pub fn save_to_temp_file(data: &[u8], extension: &str) -> Result<String, String> {
    let mut random = [0u8; 8];
    ultron_hash::fill_random(&mut random);
    let hex = ultron_hash::hex(&random);
    let path: PathBuf = jsrt::fs::temp_dir().join(format!("ultron-mcp-{hex}{extension}"));

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| error.to_string())?;
    file.write_all(data).map_err(|error| error.to_string())?;
    Ok(path.to_string_lossy().into_owned())
}

/// `formatSize` of `core/tools/truncate.ts`.
pub fn format_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1024 * 1024 {
        format!("{}KB", jsrt::number::to_fixed(bytes as f64 / 1024.0, 1))
    } else {
        format!(
            "{}MB",
            jsrt::number::to_fixed(bytes as f64 / (1024.0 * 1024.0), 1)
        )
    }
}

pub fn text_of(content: &[JsonValue]) -> String {
    content
        .iter()
        .filter(|block| block.get("type").and_then(JsonValue::as_str) == Some("text"))
        .map(|block| {
            block
                .get("text")
                .and_then(JsonValue::as_str)
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The extension a saved binary resource gets: the one its URI path ends in (1-8 alphanumerics),
/// else `.bin`.
fn extension_of(uri: &str) -> String {
    let parsed = Url::parse(uri).ok();
    let path = parsed.as_ref().map_or(uri, Url::path);
    if let Some(dot) = path.rfind('.') {
        let ext = &path[dot + 1..];
        if (1..=8).contains(&ext.len()) && ext.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return path[dot..].to_string();
        }
    }
    ".bin".into()
}

fn is_text_mime_type(mime: Option<&str>) -> bool {
    let Some(mime) = mime.filter(|value| !value.is_empty()) else {
        return false;
    };
    let kind = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    kind.starts_with("text/")
        || kind == "application/json"
        || kind.ends_with("+json")
        || kind.ends_with("+xml")
}

fn text_block(content: String) -> JsonValue {
    json_object([
        ("type", JsonValue::from("text")),
        ("text", JsonValue::from(content)),
    ])
}

/// A non-empty string field (JavaScript truthiness).
fn str_field<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(JsonValue::as_str)
        .filter(|text| !text.is_empty())
}

fn resource_link_to_content(server: &str, block: &JsonValue, readable: bool) -> JsonValue {
    let mut details: Vec<String> = str_field(block, "mimeType")
        .map(String::from)
        .into_iter()
        .collect();
    if let Some(size) = block.get("size").and_then(JsonValue::as_f64) {
        details.push(format_size(size as usize));
    }

    let read = if readable {
        format!(". Read it with await mcp.read(\"{server}\", uri)")
    } else {
        String::new()
    };
    let description =
        str_field(block, "description").map_or_else(Default::default, |desc| format!(": {desc}"));
    let title = block
        .get("title")
        .and_then(JsonValue::as_str)
        .or_else(|| block.get("name").and_then(JsonValue::as_str))
        .unwrap_or("undefined");
    let details_text = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    };
    let uri = block
        .get("uri")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();

    text_block(format!(
        "[Resource {uri} \"{title}\"{details_text}{description}{read}]"
    ))
}

fn resource_blob_to_content(
    resource: &JsonValue,
    mime: Option<&str>,
    blob: &str,
    save: OutputSaver,
) -> JsonValue {
    let uri = resource
        .get("uri")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    let data = jsrt::base64::buffer_from(blob);
    if is_text_mime_type(mime) {
        return text_block(String::from_utf8_lossy(&data).into_owned());
    }

    let kind = format!("{}, {}", mime.unwrap_or("unknown type"), format_size(data.len()));
    text_block(match save(&data, &extension_of(uri)) {
        Ok(path) => format!("[Binary resource {uri} ({kind}) saved to {path}]"),
        Err(reason) => format!("[Binary resource {uri} ({kind}) could not be saved: {reason}]"),
    })
}

fn block_to_content(
    server: &str,
    block: &JsonValue,
    readable: bool,
    save: OutputSaver,
) -> Vec<JsonValue> {
    let kind = block.get("type").and_then(JsonValue::as_str);
    if kind == Some("resource_link") {
        return vec![resource_link_to_content(server, block, readable)];
    }

    let resource = block.get("resource").unwrap_or(&JsonValue::Null);
    let mime = resource.get("mimeType").and_then(JsonValue::as_str);
    if kind == Some("resource")
        && let Some(blob) = resource.get("blob").and_then(JsonValue::as_str)
        && !mime.is_some_and(|value| value.starts_with("image/"))
    {
        return vec![resource_blob_to_content(resource, mime, blob, save)];
    }

    to_llm_content(&json_object([(
        "content",
        JsonValue::Array(vec![block.clone()]),
    )]))
}

pub fn to_model_content(
    server: &str,
    blocks: &[JsonValue],
    readable: bool,
    save: OutputSaver,
) -> Vec<JsonValue> {
    blocks
        .iter()
        .flat_map(|block| block_to_content(server, block, readable, save))
        .collect()
}

/// `convertMcpResult`: content for the REPL and whether the tool reported an error. Without
/// content blocks the structured content is returned as JSON; an error without text gets a
/// generic message.
pub fn convert_mcp_result(
    server: &str,
    tool: &str,
    result: &JsonValue,
    readable: bool,
    save: OutputSaver,
) -> JsonValue {
    let blocks = result
        .get("content")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    let mut content = if blocks.is_empty() {
        to_llm_content(result)
    } else {
        to_model_content(server, &blocks, readable, save)
    };

    let is_error = result.get("isError") == Some(&JsonValue::Bool(true));
    if is_error && text_of(&content).is_empty() {
        content.push(text_block(format!(
            "MCP tool {server}/{tool} returned an error"
        )));
    }

    json_object([
        ("content", JsonValue::Array(content)),
        ("isError", JsonValue::Bool(is_error)),
    ])
}

/// MCP App user interfaces (`ui://` URIs or the `mcp-app` profile), which only hosts that render
/// them can use.
pub fn is_mcp_app_resource(item: &JsonValue) -> bool {
    let uri = item
        .get("uri")
        .or_else(|| item.get("uriTemplate"))
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    if uri.starts_with("ui://") {
        return true;
    }

    let mime = item
        .get("mimeType")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_lowercase();
    mime.split(';').skip(1).any(|param| {
        let Some((key, value)) = param.split_once('=') else {
            return false;
        };
        let trimmed = value.trim_start();
        let unquoted = trimmed.strip_prefix('"').unwrap_or(trimmed);
        key.trim() == "profile" && unquoted.starts_with("mcp-app")
    })
}

/// A listed resource or template without `_meta` and icons, tagged with its server.
pub fn listed(server: &str, item: &JsonValue) -> JsonValue {
    let mut out = JsonMap::new();
    out.insert("server".into(), JsonValue::String(server.into()));
    if let Some(fields) = item.as_object() {
        for (key, value) in fields {
            if key != "_meta" && key != "icons" {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    JsonValue::Object(out)
}
