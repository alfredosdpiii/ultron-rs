//! Replays `fixtures/next-model.json` (recorded from the TypeScript `nextModel` of client-tui-actions.ts by
//! `fixtures/generate-next-model.mjs`): Ctrl+P / Shift+Ctrl+P over the available models, scoped by `enabledModels`
//! through `resolveModelScopeFromModels` (globs, fuzzy patterns, `:<thinking>` suffixes, Claude Code CLI models only
//! by their full reference), in the available order.

use crate::support::JsonExt;
use interactive::app::next_model;
use interactive::lane::ModelInfo;
use ultron_json::JsonValue as Value;
use std::collections::HashMap;

#[test]
fn interactive_next_model_matches_typescript() {
    let fixture: Value = ultron_json::parse(include_str!("../fixtures/next-model.json")).unwrap();
    let lists: HashMap<String, Vec<ModelInfo>> = fixture.at("lists")
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, rows)| {
            let models = rows
                .as_array()
                .unwrap()
                .iter()
                .map(|row| ModelInfo {
                    provider: row.idx(0).as_str().unwrap().into(),
                    id: row.idx(1).as_str().unwrap().into(),
                    name: row.idx(2).as_str().unwrap().into(),
                    api: if row.idx(0).as_str() == Some(config::providers::CLAUDE_CODE) {
                        config::providers::CLAUDE_CODE_API.into()
                    } else {
                        String::new()
                    },
                    reasoning: row.idx(3).as_bool().unwrap(),
                    context_window: 0,
                    thinking_levels: Vec::new(),
                })
                .collect();
            (name.clone(), models)
        })
        .collect();
    let cases = fixture.at("cases").as_array().unwrap();
    assert_eq!(cases.len(), 22);
    for case in cases {
        let list = &lists[case.at("list").as_str().unwrap()];
        let (provider, id) = case.at("current").as_str().unwrap().split_once('/').unwrap();
        let current = ModelInfo {
            provider: provider.into(),
            id: id.into(),
            name: String::new(),
            api: String::new(),
            reasoning: false,
            context_window: 0,
            thinking_levels: Vec::new(),
        };
        let enabled: Vec<String> = case.at("enabled")
            .as_array()
            .map_or_default(|a| a.iter().map(|p| p.as_str().unwrap().to_string()).collect());
        let direction = case.at("direction").as_i64().unwrap() as isize;
        let actual = match next_model(list, &current, direction, &enabled) {
            Ok(model) => (Some(format!("{}/{}", model.provider, model.id)), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let expected = (
            case.at("next").as_str().map(str::to_string),
            case.at("error").as_str().map(str::to_string),
        );
        assert_eq!(actual, expected, "{case}");
    }
}

/// A models.json provider on the Claude Code CLI API answers only to its full reference in the TUI, as in the
/// session (`isClaudeCodeModel` reads the API, not the provider).
#[test]
fn interactive_claude_code_api_models_need_their_full_reference() {
    use model_scope::ScopeModel;
    let on = |api: &str| ModelInfo {
        provider: "proxy".into(),
        id: "opus".into(),
        api: api.into(),
        ..Default::default()
    };
    assert!(on(config::providers::CLAUDE_CODE_API).full_reference_only());
    assert!(!on("anthropic-messages").full_reference_only());
}
