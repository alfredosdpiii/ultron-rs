//! Provider payload adjustments for inference frames: native contract schema injection
//! (`with_contract_schema`) and tranche output-token capping (`cap_output_tokens`).

use ultron_json::{JsonMap, JsonValue};

/// Hands a frame's contract to a provider that enforces JSON schemas natively.
/// Only the Claude Code CLI (`claude -p --json-schema`) takes it, through `json_schema`.
pub fn with_contract_schema(
    mut payload: JsonValue,
    contract: Option<&JsonValue>,
    api: &str,
) -> JsonValue {
    if api != ai::claude_code::API {
        return payload;
    }

    if let (Some(contract), JsonValue::Object(body)) = (contract, &mut payload) {
        body.insert("json_schema".into(), contract.clone());
    }

    payload
}

/// Lowers `holder[key]` to `limit` (never under `floor`) when it is a number.
fn cap_field(holder: &mut JsonMap, key: &str, limit: f64, floor: f64) -> bool {
    let Some(current) = holder.get(key).and_then(JsonValue::as_f64) else {
        return false;
    };

    holder.insert(key.into(), jsrt::json::number(floor.max(current.min(limit))));
    true
}

fn adjust_anthropic_thinking(body: &mut JsonMap) {
    let Some(max_tokens) = body.get("max_tokens").and_then(JsonValue::as_f64) else {
        return;
    };
    let Some(JsonValue::Object(thinking)) = body.get_mut("thinking") else {
        return;
    };
    if thinking.get("type").and_then(JsonValue::as_str) != Some("enabled") {
        return;
    }
    let Some(budget) = thinking.get("budget_tokens").and_then(JsonValue::as_f64) else {
        return;
    };

    let adjusted = 1024.0_f64.max(budget.min(max_tokens - 1.0));
    thinking.insert("budget_tokens".into(), jsrt::json::number(adjusted));
    body.insert(
        "max_tokens".into(),
        jsrt::json::number(max_tokens.max(adjusted + 1.0)),
    );
}

/// Caps a provider payload's output tokens at `limit`. Known fields are lowered in place;
/// an OpenAI-compatible payload without one gets one so an uncapped reply cannot overrun the hold.
pub fn cap_output_tokens(
    mut payload: JsonValue,
    limit: u64,
    api: &str,
    provider: &str,
) -> JsonValue {
    let JsonValue::Object(body) = &mut payload else {
        return payload;
    };

    let limit_float = limit as f64;
    let mut capped = false;
    capped |= cap_field(body, "max_tokens", limit_float, 1.0);
    capped |= cap_field(body, "max_completion_tokens", limit_float, 1.0);
    capped |= cap_field(body, "max_output_tokens", limit_float, 16.0);
    capped |= cap_field(body, "maxTokens", limit_float, 1.0);

    for nested in ["generationConfig", "inferenceConfig", "config"] {
        if let Some(JsonValue::Object(holder)) = body.get_mut(nested) {
            capped |= cap_field(holder, "maxOutputTokens", limit_float, 1.0);
            capped |= cap_field(holder, "maxTokens", limit_float, 1.0);
        }
    }

    adjust_anthropic_thinking(body);

    if !capped && api == "openai-completions" {
        let key = if provider == "openai" || provider == "azure-openai" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body.insert(key.into(), JsonValue::from(limit));
    }

    payload
}

/// Payload hook for one frame request: contract schema, then cap at `tranche`.
pub(crate) fn hook(contract: Option<JsonValue>, tranche: u64) -> ai::options::PayloadHook {
    std::sync::Arc::new(move |payload: &JsonValue, model: &ai::Model| {
        let payload = with_contract_schema(payload.clone(), contract.as_ref(), &model.api);
        Some(cap_output_tokens(payload, tranche, &model.api, &model.provider))
    })
}
