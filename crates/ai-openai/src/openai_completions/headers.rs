use ai_types::http::HeaderBuilder;
use ai_types::options::StreamOptions;
use ai_types::types::{Model, TranscriptContext};

use super::compat::Compat;
use crate::provider::openai_client_headers;

pub(super) fn client_headers(
    model: &Model,
    context: &TranscriptContext,
    options: &StreamOptions,
    api_key: &str,
    session_id: Option<&str>,
    compat: &Compat,
) -> HeaderBuilder {
    let affinity_format = compat
        .send_session_affinity_headers
        .then_some(compat.session_affinity_format.as_str());
    openai_client_headers(
        model,
        context,
        options,
        api_key,
        session_id,
        affinity_format,
        true,
    )
}
