use super::types::SessionWsEvent;
use crate::turn::{HttpSseProvider, ProviderChunk, ProviderRequest, StreamingProvider};
use std::sync::atomic::{AtomicBool, Ordering};

pub struct StreamTurnParams<'a> {
    pub model: &'a str,
    pub prompt: &'a str,
    pub endpoint_url: Option<&'a str>,
    pub session_id: &'a str,
    pub turn_id: &'a str,
}

pub fn filter_replay_parts(parts: &[SessionWsEvent], after_part_seq: u64) -> Vec<SessionWsEvent> {
    parts
        .iter()
        .filter(|ev| matches!(ev, SessionWsEvent::StreamPart { part_seq, .. } if *part_seq > after_part_seq))
        .cloned()
        .collect()
}

impl<'a> StreamTurnParams<'a> {
    pub fn new(
        model: &'a str,
        prompt: &'a str,
        endpoint_url: Option<&'a str>,
        session_id: &'a str,
        turn_id: &'a str,
    ) -> Self {
        Self {
            model,
            prompt,
            endpoint_url,
            session_id,
            turn_id,
        }
    }
}

pub struct StreamTurnOutcome {
    pub text: String,
    pub cancelled: bool,
}

fn make_part(params: &StreamTurnParams<'_>, part_seq: u64, kind: &str, text: String, done: bool) -> SessionWsEvent {
    SessionWsEvent::StreamPart {
        session_id: params.session_id.to_owned(),
        turn_id: params.turn_id.to_owned(),
        part_seq,
        kind: kind.to_owned(),
        text,
        done,
    }
}

fn chunk_to_event(params: &StreamTurnParams<'_>, part_seq: u64, chunk: ProviderChunk) -> Option<SessionWsEvent> {
    match chunk {
        ProviderChunk::TextDelta { text } => Some(make_part(params, part_seq, "text_delta", text, false)),
        ProviderChunk::Usage { usage } => Some(make_part(
            params,
            part_seq,
            "usage",
            serde_json::json!({ "inputTokens": usage.input_tokens, "outputTokens": usage.output_tokens }).to_string(),
            false,
        )),
        ProviderChunk::Stop { .. } => Some(make_part(params, part_seq, "stop", String::new(), true)),
        _ => None,
    }
}

fn open_local_provider(endpoint_url: Option<&str>) -> Option<HttpSseProvider> {
    let url = endpoint_url.filter(|u| u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:"))?;
    HttpSseProvider::parse(url).ok()
}

pub async fn stream_assistant_reply<F>(
    params: &StreamTurnParams<'_>,
    cancelled: &AtomicBool,
    mut emit: F,
) -> StreamTurnOutcome
where
    F: FnMut(SessionWsEvent),
{
    if cancelled.load(Ordering::SeqCst) {
        return StreamTurnOutcome {
            text: String::new(),
            cancelled: true,
        };
    }
    let fallback = format!("[{}] {}", params.model, params.prompt);
    let Some(provider) = open_local_provider(params.endpoint_url) else {
        emit(make_part(params, 1, "text_delta", fallback.clone(), true));
        return StreamTurnOutcome {
            text: fallback,
            cancelled: false,
        };
    };
    let req = ProviderRequest {
        session_id: params.session_id.to_owned(),
        turn_id: params.turn_id.to_owned(),
        model: params.model.to_owned(),
        prompt: params.prompt.to_owned(),
        steering: Vec::new(),
        tools: Vec::new(),
    };
    let Ok(mut rx) = provider.stream_turn(req).await else {
        return StreamTurnOutcome {
            text: fallback,
            cancelled: false,
        };
    };
    let mut collected = String::new();
    let mut part_seq: u64 = 0;
    while let Some(ev) = rx.recv().await {
        if cancelled.load(Ordering::SeqCst) {
            return StreamTurnOutcome {
                text: collected,
                cancelled: true,
            };
        }
        if let Some(ws_ev) = chunk_to_event(params, part_seq.saturating_add(1), ev.chunk) {
            if let SessionWsEvent::StreamPart { ref kind, ref text, .. } = ws_ev
                && kind == "text_delta"
            {
                collected.push_str(text);
            }
            part_seq = part_seq.saturating_add(1);
            emit(ws_ev);
        }
    }
    let was_cancelled = cancelled.load(Ordering::SeqCst);
    StreamTurnOutcome {
        text: if collected.is_empty() && !was_cancelled {
            fallback
        } else {
            collected
        },
        cancelled: was_cancelled,
    }
}
