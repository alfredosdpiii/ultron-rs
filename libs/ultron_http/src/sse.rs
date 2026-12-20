//! Server-sent events: parsing per the browser and provider clients,
//! encoding per the workbench serve loop.

/// One dispatched frame.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SseEvent {
    /// `data:` lines, joined with `\n`.
    pub data: String,
    /// `event:` field, when present.
    pub event: Option<String>,
    /// `id:` field, when present.
    pub id: Option<String>,
    /// `retry:` field, when present.
    pub retry: Option<String>,
}

impl SseEvent {
    /// The OpenAI-style stream terminator.
    pub fn is_done_sentinel(&self) -> bool {
        self.data.trim() == "[DONE]"
    }
}

/// Buffering frame parser: feed wire bytes, receive complete events.
///
/// Framing happens on bytes, so a multi-byte UTF-8 sequence split by a
/// socket chunk boundary survives; each completed frame decodes whole.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    pending: SseEvent,
}

impl SseParser {
    pub fn new() -> SseParser {
        SseParser {
            buffer: Vec::new(),
            pending: SseEvent::default(),
        }
    }

    /// Consumes `chunk` and returns every event whose blank line landed.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        self.drain(false)
    }

    /// Flushes a trailing frame that never met its blank line, as the
    /// provider clients do at end of stream.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        self.drain(true)
    }

    fn drain(&mut self, at_end: bool) -> Vec<SseEvent> {
        if at_end && buffer_has_content(&self.buffer) {
            self.buffer.extend_from_slice(b"\n\n");
        }

        let mut events = Vec::new();
        while let Some(index) = find_frame_end(&self.buffer) {
            let chunk: Vec<u8> = self.buffer[..index].to_vec();
            self.buffer.drain(..index + 2);

            let event = self.absorb(&chunk);
            if event.data.is_empty() && event.event.is_none() {
                continue;
            }

            events.push(event);
        }

        events
    }

    /// Folds one frame's field lines into the pending event.
    fn absorb(&mut self, chunk: &[u8]) -> SseEvent {
        let text = String::from_utf8_lossy(chunk);
        for line in text.split('\n') {
            let line = line.trim_end_matches('\r');

            if line.starts_with(':') || line.is_empty() {
                continue;
            }

            let (field, value) = match line.split_once(':') {
                Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
                None => (line, ""),
            };

            match field {
                "data" => self.append_data(value),
                "event" => self.pending.event = Some(value.to_string()),
                "id" => self.pending.id = Some(value.to_string()),
                "retry" => self.pending.retry = Some(value.to_string()),
                _ => {}
            }
        }

        std::mem::take(&mut self.pending)
    }

    /// Joins a `data:` line onto the pending event.
    fn append_data(&mut self, value: &str) {
        if self.pending.data.is_empty() {
            self.pending.data = value.to_string();
            return;
        }

        self.pending.data.push('\n');
        self.pending.data.push_str(value);
    }
}

/// The first `\n\n` in the buffer, as an offset.
fn find_frame_end(buffer: &[u8]) -> Option<usize> {
    let mut cursor = 0;
    while cursor + 1 < buffer.len() {
        if buffer[cursor] == b'\n' && buffer[cursor + 1] == b'\n' {
            return Some(cursor);
        }

        cursor += 1;
    }

    None
}

/// Whether the buffer holds anything beyond ASCII whitespace.
fn buffer_has_content(buffer: &[u8]) -> bool {
    buffer
        .iter()
        .any(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
}

/// Writes the frame shapes the workbench server emits.
#[derive(Debug, Default)]
pub struct SseEncoder;

impl SseEncoder {
    /// The `text/event-stream` response head and connect comment.
    pub fn preamble() -> Vec<u8> {
        let head = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: text/event-stream\r\n",
            "Cache-Control: no-cache\r\n",
            "Connection: close\r\n",
            "\r\n",
        );

        let mut out = head.as_bytes().to_vec();
        out.extend_from_slice(b": connected\n\n");

        out
    }

    /// One `data:` frame carrying serialized JSON.
    pub fn data_frame(serialized: &str) -> Vec<u8> {
        format!("data: {serialized}\n\n").into_bytes()
    }

    /// A comment frame, used for keepalives.
    pub fn comment(text: &str) -> Vec<u8> {
        format!(": {text}\n\n").into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_need_blank_lines() {
        let mut parser = SseParser::new();
        assert!(parser.feed(b"data: {\"a\":1}").is_empty());

        let events = parser.feed(b"\n\n");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"a\":1}");
    }

    #[test]
    fn multiline_data_joins() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: one\ndata: two\n\n");

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "one\ntwo");
    }

    #[test]
    fn comments_and_keepalives_yield_nothing() {
        let mut parser = SseParser::new();
        assert!(parser.feed(b": connected\n\n").is_empty());
        assert!(parser.feed(b": keepalive\n\n").is_empty());
        assert!(parser.feed(b"\n\n").is_empty());
    }

    #[test]
    fn done_sentinel_detected() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: [DONE]\n\n");

        assert!(events[0].is_done_sentinel());

        let mut parser = SseParser::new();
        let events = parser.feed(b"data: {\"ok\":true}\n\n");

        assert!(!events[0].is_done_sentinel());
    }

    #[test]
    fn standard_fields_parse() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"event: delta\nid: 7\nretry: 1200\ndata: x\n\n");

        let event = &events[0];
        assert_eq!(event.event.as_deref(), Some("delta"));
        assert_eq!(event.id.as_deref(), Some("7"));
        assert_eq!(event.retry.as_deref(), Some("1200"));
        assert_eq!(event.data, "x");
    }

    #[test]
    fn finish_flushes_remainder() {
        let mut parser = SseParser::new();
        parser.feed(b"data: partial");

        let events = parser.finish();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "partial");
    }

    #[test]
    fn bare_lf_terminators_work() {
        let mut parser = SseParser::new();
        let events = parser.feed(b"data: a\n\ndata: b\n\n");

        assert_eq!(events.len(), 2);
        assert_eq!(events[1].data, "b");
    }

    #[test]
    fn encoder_frames_match_serve_writes() {
        assert!(SseEncoder::preamble().starts_with(b"HTTP/1.1 200 OK\r\n"));
        assert!(SseEncoder::preamble().ends_with(b": connected\n\n"));
        assert_eq!(SseEncoder::data_frame("{\"v\":1}"), b"data: {\"v\":1}\n\n");
        assert_eq!(SseEncoder::comment("keepalive"), b": keepalive\n\n");
    }

    #[test]
    fn encoded_round_trips_through_parser() {
        let mut parser = SseParser::new();
        let frame = SseEncoder::data_frame("{\"text\":\"hi\"}");

        let events = parser.feed(&frame);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"text\":\"hi\"}");
    }

    #[test]
    fn split_utf8_chunks_reassemble() {
        let payload = "data: 你好\n\n".as_bytes().to_vec();
        let split = payload.len() / 2;

        let mut parser = SseParser::new();
        assert!(parser.feed(&payload[..split]).is_empty());

        let events = parser.feed(&payload[split..]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "你好");
    }
}
