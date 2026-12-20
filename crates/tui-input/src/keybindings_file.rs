//! `<agentDir>/keybindings.json` loading, legacy name migration, and deterministic ordering.

use std::path::{Path, PathBuf};

use ultron_json::{JsonMap, JsonValue, parse};

use crate::keybindings::{KeybindingDefinition, UserBindings};

/// The keybindings filename under the agent directory.
pub const KEYBINDINGS_FILE: &str = "keybindings.json";

/// Legacy keybinding name -> canonical keybinding id.
pub const KEYBINDING_NAME_MIGRATIONS: [(&str, &str); 59] = [
    ("cursorUp", "tui.editor.cursorUp"),
    ("cursorDown", "tui.editor.cursorDown"),
    ("cursorLeft", "tui.editor.cursorLeft"),
    ("cursorRight", "tui.editor.cursorRight"),
    ("cursorWordLeft", "tui.editor.cursorWordLeft"),
    ("cursorWordRight", "tui.editor.cursorWordRight"),
    ("cursorLineStart", "tui.editor.cursorLineStart"),
    ("cursorLineEnd", "tui.editor.cursorLineEnd"),
    ("jumpForward", "tui.editor.jumpForward"),
    ("jumpBackward", "tui.editor.jumpBackward"),
    ("pageUp", "tui.editor.pageUp"),
    ("pageDown", "tui.editor.pageDown"),
    ("deleteCharBackward", "tui.editor.deleteCharBackward"),
    ("deleteCharForward", "tui.editor.deleteCharForward"),
    ("deleteWordBackward", "tui.editor.deleteWordBackward"),
    ("deleteWordForward", "tui.editor.deleteWordForward"),
    ("deleteToLineStart", "tui.editor.deleteToLineStart"),
    ("deleteToLineEnd", "tui.editor.deleteToLineEnd"),
    ("yank", "tui.editor.yank"),
    ("yankPop", "tui.editor.yankPop"),
    ("undo", "tui.editor.undo"),
    ("newLine", "tui.input.newLine"),
    ("submit", "tui.input.submit"),
    ("tab", "tui.input.tab"),
    ("copy", "tui.input.copy"),
    ("selectUp", "tui.select.up"),
    ("selectDown", "tui.select.down"),
    ("selectPageUp", "tui.select.pageUp"),
    ("selectPageDown", "tui.select.pageDown"),
    ("selectConfirm", "tui.select.confirm"),
    ("selectCancel", "tui.select.cancel"),
    ("interrupt", "app.interrupt"),
    ("clear", "app.clear"),
    ("exit", "app.exit"),
    ("suspend", "app.suspend"),
    ("cycleThinkingLevel", "app.thinking.cycle"),
    ("cycleModelForward", "app.model.cycleForward"),
    ("cycleModelBackward", "app.model.cycleBackward"),
    ("selectModel", "app.model.select"),
    ("expandTools", "app.tools.expand"),
    ("toggleThinking", "app.thinking.toggle"),
    ("toggleSessionNamedFilter", "app.session.toggleNamedFilter"),
    ("externalEditor", "app.editor.external"),
    ("followUp", "app.message.followUp"),
    ("dequeue", "app.message.dequeue"),
    ("pasteImage", "app.clipboard.pasteImage"),
    ("newSession", "app.session.new"),
    ("tree", "app.session.tree"),
    ("fork", "app.session.fork"),
    ("resume", "app.session.resume"),
    ("treeFoldOrUp", "app.tree.foldOrUp"),
    ("treeUnfoldOrDown", "app.tree.unfoldOrDown"),
    ("treeEditLabel", "app.tree.editLabel"),
    ("treeToggleLabelTimestamp", "app.tree.toggleLabelTimestamp"),
    ("toggleSessionPath", "app.session.togglePath"),
    ("toggleSessionSort", "app.session.toggleSort"),
    ("renameSession", "app.session.rename"),
    ("deleteSession", "app.session.delete"),
    ("deleteSessionNoninvasive", "app.session.deleteNoninvasive"),
];

fn migrated_name(key: &str) -> &str {
    KEYBINDING_NAME_MIGRATIONS
        .iter()
        .find(|(legacy, _)| *legacy == key)
        .map_or(key, |(_, id)| id)
}

/// Rename legacy keys (dropping them when the new name is also present), order by `order`
/// first and remaining keys sorted alphabetically; returns `true` when anything changed.
pub fn migrate_keybindings_config(raw: &JsonMap, order: &[&str]) -> (JsonMap, bool) {
    let mut config = JsonMap::new();
    let mut migrated = false;
    for (key, value) in raw {
        let next = migrated_name(key);
        if next != key {
            migrated = true;
            if raw.contains_key(next) {
                continue;
            }
        }
        config.insert(next.to_string(), value.clone());
    }
    let mut ordered = JsonMap::new();
    for id in order {
        if let Some(value) = config.get(id) {
            ordered.insert((*id).to_string(), value.clone());
        }
    }
    let mut extras: Vec<&String> = config
        .keys()
        .filter(|key| !ordered.contains_key(key))
        .collect();
    extras.sort();
    for key in extras {
        if let Some(value) = config.get(key) {
            ordered.insert(key.clone(), value.clone());
        }
    }
    (ordered, migrated)
}

/// Keep string bindings and all-string array bindings; drop all other value types.
pub fn to_user_bindings(config: &JsonMap) -> UserBindings {
    config
        .iter()
        .filter_map(|(id, binding)| {
            let keys = match binding {
                JsonValue::String(key) => vec![key.clone()],
                JsonValue::Array(items) => items
                    .iter()
                    .map(|item| item.as_str().map(str::to_string))
                    .collect::<Option<Vec<_>>>()?,
                _ => return None,
            };
            Some((id.clone(), Some(keys)))
        })
        .collect()
}

fn load_raw(path: &Path) -> Option<JsonMap> {
    let text = std::fs::read_to_string(path).ok()?;
    let trimmed = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match parse(trimmed).ok()? {
        JsonValue::Object(map) => Some(map),
        JsonValue::Array(items) => {
            let mut map = JsonMap::with_capacity(items.len());
            for (idx, val) in items.into_iter().enumerate() {
                map.insert(idx.to_string(), val);
            }
            Some(map)
        }
        _ => None,
    }
}

/// Load user bindings from `path`, migrating legacy names and ordering by `definitions`.
pub fn load_user_bindings(path: &Path, definitions: &[KeybindingDefinition]) -> UserBindings {
    let Some(raw) = load_raw(path) else {
        return Vec::new();
    };
    let order: Vec<&str> = definitions.iter().map(|def| def.id).collect();
    to_user_bindings(&migrate_keybindings_config(&raw, &order).0)
}

/// `<agentDir>/keybindings.json`.
pub fn keybindings_path(agent_dir: &Path) -> PathBuf {
    agent_dir.join(KEYBINDINGS_FILE)
}
