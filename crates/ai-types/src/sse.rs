//! Server-sent event decoding (`event:`/`data:` fields, LF/CRLF/CR framing).

use crate::http::{AbortSignal, Failure, HeaderMap, HttpResponse, Read, Sdk, is_aborted, read_chunk};
use jsrt::json_parse::parse_json;
use ultron_json::{JsonValue, json_object};

/// The earliest frame boundary in `buffer` (its offset and length): at each offset, the first of
/// `separators` that starts there.
pub fn frame_boundary(buffer: &[u8], separators: &[&str]) -> Option<(usize, usize)> {
    (0..buffer.len()).find_map(|offset| {
        separators
            .iter()
            .find(|sep| buffer[offset..].starts_with(sep.as_bytes()))
            .map(|sep| (offset, sep.len()))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerSentEvent {
    pub event: Option<String>,
    pub data: String,
    /// Every non-blank line of the event, comments included.
    pub raw: Vec<String>,
}

#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    raw: Vec<String>,
}

impl SseDecoder {
    /// Decode the complete lines in `chunk`. A CR at the end of the buffered bytes waits for the
    /// next chunk, so a CRLF split across chunks stays one line break.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<ServerSentEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0;
        let mut index = 0;

        while index < self.buffer.len() {
            let byte = self.buffer[index];
            if byte != b'\n' && byte != b'\r' {
                index += 1;
                continue;
            }
            if byte == b'\r' && index + 1 == self.buffer.len() {
                break;
            }
            let line = String::from_utf8_lossy(&self.buffer[start..index]).into_owned();
            let next = if byte == b'\r' && self.buffer[index + 1] == b'\n' {
                index + 2
            } else {
                index + 1
            };
            events.extend(self.line(line));
            start = next;
            index = next;
        }

        self.buffer.drain(..start);
        events
    }

    /// End of body: the unterminated last line is decoded; `flush_trailing` also emits an event
    /// that no blank line closed (the Anthropic decoder does, the OpenAI SDK does not).
    pub fn finish(&mut self, flush_trailing: bool) -> Vec<ServerSentEvent> {
        let mut events = Vec::new();
        if !self.buffer.is_empty() {
            let rest = std::mem::take(&mut self.buffer);
            let text = String::from_utf8_lossy(&rest);
            let line = text.strip_suffix('\r').unwrap_or(&text).to_string();
            events.extend(self.line(line));
        }
        if flush_trailing {
            events.extend(self.flush());
        }
        events
    }

    fn flush(&mut self) -> Option<ServerSentEvent> {
        if self.event.is_none() && self.data.is_empty() {
            return None;
        }
        Some(ServerSentEvent {
            event: self.event.take(),
            data: std::mem::take(&mut self.data).join("\n"),
            raw: std::mem::take(&mut self.raw),
        })
    }

    fn line(&mut self, line: String) -> Option<ServerSentEvent> {
        if line.is_empty() {
            return self.flush();
        }
        self.raw.push(line.clone());
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.find(':') {
            Some(colon) => (&line[..colon], &line[colon + 1..]),
            None => (line.as_str(), ""),
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_string()),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
        None
    }
}

fn process_openai_event(
    sse: ServerSentEvent,
    headers: &HeaderMap,
    done: &mut bool,
    handle: &mut impl FnMut(&JsonValue) -> Result<(), Failure>,
) -> Result<(), Failure> {
    if *done {
        return Ok(());
    }
    if sse.data.starts_with("[DONE]") {
        *done = true;
        return Ok(());
    }
    if sse
        .event
        .as_deref()
        .is_some_and(|name| name.starts_with("thread."))
    {
        return Ok(());
    }

    let data = parse_json(&sse.data).map_err(|err| Failure::plain(err.to_string()))?;
    if let Some(error) = data
        .get("error")
        .filter(|err| jsrt::value::truthy(Some(err)))
    {
        return Err(Failure::api(
            Sdk::OpenAi,
            None,
            Some(headers.clone()),
            Some(json_object! { "error" => error.clone() }),
            None,
        ));
    }

    handle(&data)
}

fn process_openai_events(
    events: Vec<ServerSentEvent>,
    headers: &HeaderMap,
    done: &mut bool,
    handle: &mut impl FnMut(&JsonValue) -> Result<(), Failure>,
) -> Result<(), Failure> {
    for sse in events {
        process_openai_event(sse, headers, done, handle)?;
    }
    Ok(())
}

/// The OpenAI SDK stream: JSON per `data:` event until `[DONE]`; a body with `error` throws an
/// API error. An abort ends the stream quietly, as the SDK does.
pub async fn read_openai_stream(
    response: &mut HttpResponse,
    signal: Option<&AbortSignal>,
    mut handle: impl FnMut(&JsonValue) -> Result<(), Failure>,
) -> Result<bool, Failure> {
    let headers = response.headers.clone();
    let mut decoder = SseDecoder::default();
    let mut done = false;

    loop {
        match read_chunk(response.body.as_mut(), signal).await {
            Read::Chunk(bytes) => {
                process_openai_events(decoder.push(&bytes), &headers, &mut done, &mut handle)?;
                if is_aborted(signal) {
                    return Ok(done);
                }
            }
            Read::End => break,
            Read::Aborted => return Ok(done),
            Read::Failed(error) => return Err(Failure::plain(error)),
        }
    }

    process_openai_events(decoder.finish(false), &headers, &mut done, &mut handle)?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_splits_crlf_and_flushes() {
        let mut decoder = SseDecoder::default();
        assert!(decoder.push(b": keepalive\r").is_empty());
        let events = decoder.push(b"\nevent: ping\ndata: one\ndata: two\r\n\r\ndata: tail");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event.as_deref(), Some("ping"));
        assert_eq!(events[0].data, "one\ntwo");

        let trailing = decoder.finish(true);
        assert_eq!(trailing.len(), 1);
        assert_eq!(trailing[0].data, "tail");
    }
}
