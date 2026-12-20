//! Cloudflare endpoints (`api/cloudflare.ts`, `providers/cloudflare-stream.ts`): base URLs with
//! `{CLOUDFLARE_ACCOUNT_ID}` / `{CLOUDFLARE_GATEWAY_ID}` placeholders that materialize from the
//! resolved provider env before dispatch. Requests then go through the API implementation of
//! the model unchanged.
//!
//! Note: `CloudflareAuth` (`ApiKeyAuth` impl) lives in `ai-auth` once the auth traits are
//! ported; this module provides the endpoint resolution helpers and auth-kind discriminant.

use ai_types::env::ProviderEnv;
use ai_types::types::Model;

/// Which Cloudflare endpoint an auth configuration targets (`providers/cloudflare-auth.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudflareAuthKind {
    WorkersAi,
    AiGateway,
}

/// Replace `{CLOUDFLARE_ACCOUNT_ID}` and `{CLOUDFLARE_GATEWAY_ID}` placeholders present in
/// `env`; a model without an env, or whose URL does not change, is returned as is.
pub fn resolve_cloudflare_model(model: &Model, env: Option<&ProviderEnv>) -> Model {
    let Some(env) = env else {
        return model.clone();
    };
    let mut base_url = model.base_url.clone();
    for name in ["CLOUDFLARE_ACCOUNT_ID", "CLOUDFLARE_GATEWAY_ID"] {
        if let Some(value) = env.get(name) {
            base_url = base_url.replace(&format!("{{{name}}}"), value);
        }
    }
    Model {
        base_url,
        ..model.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::{JsonDecode, parse};

    fn sample_model(base_url: &str) -> Model {
        let raw = format!(
            concat!(
                r#"{{"id":"claude-3-5-sonnet","name":"Claude","api":"anthropic-messages","#,
                r#""provider":"cloudflare-ai-gateway","baseUrl":"{}","reasoning":false,"#,
                r#""input":["text"],"cost":{{"input":0,"output":0,"cacheRead":0,"cacheWrite":0}},"#,
                r#""contextWindow":200000,"maxTokens":8192}}"#
            ),
            base_url
        );
        let value = parse(&raw).expect("valid model json");
        Model::from_json(&value).expect("decode model")
    }

    const GATEWAY_URL: &str = concat!(
        "https://gateway.ai.cloudflare.com/v1/",
        "{CLOUDFLARE_ACCOUNT_ID}/{CLOUDFLARE_GATEWAY_ID}/anthropic"
    );

    #[test]
    fn resolves_account_and_gateway() {
        let model = sample_model(GATEWAY_URL);
        let mut env = ProviderEnv::new();
        env.insert("CLOUDFLARE_ACCOUNT_ID".into(), "acct-123".into());
        env.insert("CLOUDFLARE_GATEWAY_ID".into(), "gw-456".into());

        let resolved = resolve_cloudflare_model(&model, Some(&env));
        assert_eq!(
            resolved.base_url,
            "https://gateway.ai.cloudflare.com/v1/acct-123/gw-456/anthropic"
        );
    }

    #[test]
    fn leaves_url_unchanged_without_env() {
        let template =
            "https://api.cloudflare.com/client/v4/accounts/{CLOUDFLARE_ACCOUNT_ID}/ai/v1";
        let model = sample_model(template);

        let resolved = resolve_cloudflare_model(&model, None);
        assert_eq!(resolved.base_url, template);
    }

    #[test]
    fn leaves_missing_placeholder_intact() {
        let model = sample_model(GATEWAY_URL);
        let mut env = ProviderEnv::new();
        env.insert("CLOUDFLARE_ACCOUNT_ID".into(), "acct-123".into());

        let resolved = resolve_cloudflare_model(&model, Some(&env));
        assert_eq!(
            resolved.base_url,
            "https://gateway.ai.cloudflare.com/v1/acct-123/{CLOUDFLARE_GATEWAY_ID}/anthropic"
        );
    }
}
