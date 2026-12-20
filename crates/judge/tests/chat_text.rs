//! The chat rung on a model that returns only text (`claude-code`): no `answer` tool, the schema
//! in the prompt, and the JSON object in the reply read as the answers.

use ai::{AssistantMessage, Message, TranscriptContext};
use judge::question::parse_questions;
use judge::{Backend, Chat, ChatModel};
use kernel::Signal;
use std::sync::{Arc, Mutex};
use ultron_json::{JsonDecode, JsonValue, json_object, to_json_string};

/// A text-only model that records the request and replies with `text`.
struct TextOnly {
    text: String,
    asked: Mutex<Option<TranscriptContext>>,
}

impl ChatModel for TextOnly {
    fn complete(
        &self,
        model_ref: &str,
        context: &TranscriptContext,
        _signal: &Signal,
    ) -> Result<AssistantMessage, String> {
        *self.asked.lock().unwrap() = Some(context.clone());
        let (provider, model) = model_ref.split_once('/').unwrap();
        let usage = ultron_json::parse(
            r#"{"input": 300, "output": 20, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 320,
                "cost": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "total": 0}}"#,
        )
        .unwrap();

        let content = JsonValue::Array(vec![json_object! {
            "type" => "text",
            "text" => self.text.as_str(),
        }]);

        let payload = json_object! {
            "role" => "assistant",
            "content" => content,
            "api" => "claude-code",
            "provider" => provider,
            "model" => model,
            "usage" => usage,
            "stopReason" => "stop",
            "timestamp" => 0_i64,
        };
        Ok(AssistantMessage::from_json(&payload).unwrap())
    }

    fn takes_tools(&self, _model_ref: &str) -> bool {
        false
    }
}

#[test]
fn chat_text_only_reads_json_reply() {
    let questions = parse_questions(&json_object! {
        "shown" => json_object! {
            "type" => "yesno",
            "instructions" => "Does the quoted code show the claim?",
        },
    })
    .unwrap();

    let model = Arc::new(TextOnly {
        text: "Here is my answer:\n{\"shown\": {\"value\": false, \"confidence\": 0.8}}".into(),
        asked: Mutex::new(None),
    });
    let chat = Chat {
        model: "claude-code/haiku".into(),
        chat: model.clone(),
    };
    let reply = chat.call("diff and source", &questions, &Signal::new()).unwrap();
    assert_eq!(reply.answers[0].value, JsonValue::Bool(false));
    assert_eq!(reply.model, "claude-code/haiku");

    let asked = model.asked.lock().unwrap().clone().unwrap();
    let Message::System(system) = &asked.messages[0] else {
        panic!("no system message")
    };
    assert!(
        system.tools_added.is_none(),
        "a text-only model is offered no tool"
    );

    let user = to_json_string(&asked.messages[1]);
    assert!(user.contains("JSON schema"), "{user}");
    assert!(user.contains("\\\"confidence\\\""), "{user}");
}
