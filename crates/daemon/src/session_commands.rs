//! The session's own commands typed as a prompt (Rust-only): `/goal [args]` (the session goal), `/persona
//! on|off|auto` and `/keepgoing [on|off]` (the session's persona toggle and keep-going mode). The worker answers
//! them where every client's prompt enters it (`ultron.agent-controller.prompt`, the `op` service's `prompt`), so `-p`,
//! `--mode json`, RPC and ACP clients get the command, never a model turn that reads it as text. A command's answer
//! is `{"command": <name>, "text": <its reply>, "data": <the operation's answer>}` in place of a run's.

use crate::json_ext::JsonExt;
use ultron_json::JsonValue as Value;
use session_core::core::Op;

/// The command a prompt `message` is, as `(name, operation)`; `None` for any other text (a turn).
pub fn command(message: &str) -> Option<(&'static str, Op)> {
    let text = jsrt::string::trim(message);
    if let Some(rest) = text.strip_prefix("/observer")
        && (rest.is_empty() || rest.starts_with(jsrt::string::is_space))
    {
        return Some((
            "observer",
            Op::Observer {
                args: jsrt::string::trim(rest).to_string(),
            },
        ));
    }
    if let Some(rest) = text.strip_prefix("/goal")
        && (rest.is_empty() || rest.starts_with(jsrt::string::is_space))
    {
        return Some((
            "goal",
            Op::Goal {
                args: jsrt::string::trim(rest).to_string(),
            },
        ));
    }
    if !text.starts_with('/') {
        return None;
    }
    let (name, args) = resources::keep_going::toggle_command(text)?;
    Some(match name {
        "keepgoing" => ("keepgoing", Op::KeepGoing { args }),
        _ => ("persona", Op::Persona { args }),
    })
}

/// The answer to command `name` whose operation answered `data`.
pub fn answer(name: &str, data: Option<Value>) -> Value {
    let data = data.unwrap_or(Value::Null);
    let text = match &data {
        Value::String(text) => text.clone(),
        other => other.at("text").as_str().unwrap_or_default().to_string(),
    };
    json!({"command": name, "text": text, "data": data})
}
