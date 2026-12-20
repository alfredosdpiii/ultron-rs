//! The render settings the transcript reads: replays fixtures/render-settings.json (AssistantMessageComponent with
//! `getMarkdownThemeWithSettings()`'s `codeBlockIndent`, and UserMessageComponent, under
//! `getCapabilities().hyperlinks`, recorded by fixtures/generate-render-settings.mjs) through
//! `interactive::render_settings` and the Rust components.

use crate::support::JsonExt;
use crate::support;
use std::rc::Rc;

use interactive::render_settings::{self, RenderSettings};
use interactive::{AssistantBlock, AssistantMessage, AssistantView, UserMessage};
use ultron_json::JsonValue as Value;
use tui::Component;

#[test]
fn interactive_render_settings_reach_the_transcript_markdown_like_ts() {
    let fixture: Value = ultron_json::parse(include_str!("../fixtures/render-settings.json")).unwrap();
    let text = fixture.at("text").as_str().unwrap().to_string();
    let theme = support::dark_theme();
    for case in fixture.at("cases").as_array().unwrap() {
        render_settings::set(RenderSettings {
            hyperlinks: case.at("hyperlinks").as_bool() == Some(true),
            code_block_indent: case.at("codeBlockIndent").as_str().map(str::to_string),
            ..RenderSettings::default()
        });
        let width = case.at("width").as_u64().unwrap() as usize;
        let lines = match case.at("kind").as_str().unwrap() {
            "assistant" => AssistantMessage {
                theme: Rc::clone(&theme),
                message: AssistantView {
                    content: vec![AssistantBlock::Text(text.clone())],
                    stop_reason: "stop".into(),
                    error_message: None,
                },
                hide_thinking: false,
                hidden_thinking_label: "Thinking...".into(),
                output_pad: 1,
                thinking_overrides: Vec::new(),
                code_highlight: None,
            }
            .render(width),
            _ => UserMessage {
                theme: Rc::clone(&theme),
                text: text.clone(),
                output_pad: 1,
            }
            .render(width),
        };
        let want: Vec<String> = case.at("lines")
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            lines, want,
            "{} indent {:?} hyperlinks {} at {width}",
            case.at("kind"), case.at("codeBlockIndent"), case.at("hyperlinks")
        );
    }
    render_settings::set(RenderSettings::default());
}
