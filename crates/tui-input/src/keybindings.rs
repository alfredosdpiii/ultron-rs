//! Keybinding registry and default editor/navigation bindings (`TUI_KEYBINDINGS`).

use std::cell::Cell;
use std::rc::Rc;

use crate::keys::{KeyContext, matches_key};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeybindingDefinition {
    pub id: &'static str,
    pub default_keys: Vec<String>,
    pub description: &'static str,
}

impl KeybindingDefinition {
    pub fn new(id: &'static str, keys: &[&str], description: &'static str) -> Self {
        KeybindingDefinition {
            id,
            default_keys: keys.iter().map(|key| (*key).to_string()).collect(),
            description,
        }
    }
}

const DEFAULT_BINDINGS: &[(&str, &[&str], &str)] = &[
    ("tui.editor.cursorUp", &["up"], "Move cursor up"),
    ("tui.editor.cursorDown", &["down"], "Move cursor down"),
    (
        "tui.editor.historyPrevious",
        &[],
        "Select previous prompt history entry",
    ),
    (
        "tui.editor.historyNext",
        &[],
        "Select next prompt history entry",
    ),
    (
        "tui.editor.cursorLeft",
        &["left", "ctrl+b"],
        "Move cursor left",
    ),
    (
        "tui.editor.cursorRight",
        &["right", "ctrl+f"],
        "Move cursor right",
    ),
    (
        "tui.editor.cursorWordLeft",
        &["alt+left", "ctrl+left", "alt+b"],
        "Move cursor word left",
    ),
    (
        "tui.editor.cursorWordRight",
        &["alt+right", "ctrl+right", "alt+f"],
        "Move cursor word right",
    ),
    (
        "tui.editor.cursorLineStart",
        &["home", "ctrl+home", "ctrl+a"],
        "Move to line start",
    ),
    (
        "tui.editor.cursorLineEnd",
        &["end", "ctrl+end", "ctrl+e"],
        "Move to line end",
    ),
    (
        "tui.editor.jumpForward",
        &["ctrl+]"],
        "Jump forward to character",
    ),
    (
        "tui.editor.jumpBackward",
        &["ctrl+alt+]"],
        "Jump backward to character",
    ),
    ("tui.editor.pageUp", &["pageUp", "ctrl+pageUp"], "Page up"),
    (
        "tui.editor.pageDown",
        &["pageDown", "ctrl+pageDown"],
        "Page down",
    ),
    (
        "tui.editor.deleteCharBackward",
        &["backspace"],
        "Delete character backward",
    ),
    (
        "tui.editor.deleteCharForward",
        &["delete", "ctrl+d"],
        "Delete character forward",
    ),
    (
        "tui.editor.deleteWordBackward",
        &["ctrl+w", "alt+backspace"],
        "Delete word backward",
    ),
    (
        "tui.editor.deleteWordForward",
        &["alt+d", "alt+delete"],
        "Delete word forward",
    ),
    (
        "tui.editor.deleteToLineStart",
        &["ctrl+u"],
        "Delete to line start",
    ),
    (
        "tui.editor.deleteToLineEnd",
        &["ctrl+k"],
        "Delete to line end",
    ),
    ("tui.editor.yank", &["ctrl+y"], "Yank"),
    ("tui.editor.yankPop", &["alt+y"], "Yank pop"),
    ("tui.editor.undo", &["ctrl+-"], "Undo"),
    (
        "tui.input.newLine",
        &["shift+enter", "ctrl+j"],
        "Insert newline",
    ),
    ("tui.input.submit", &["enter"], "Submit input"),
    ("tui.input.tab", &["tab"], "Tab / autocomplete"),
    ("tui.input.copy", &["ctrl+c"], "Copy selection"),
    ("tui.select.up", &["up"], "Move selection up"),
    ("tui.select.down", &["down"], "Move selection down"),
    ("tui.select.pageUp", &["pageUp"], "Selection page up"),
    ("tui.select.pageDown", &["pageDown"], "Selection page down"),
    ("tui.select.confirm", &["enter"], "Confirm selection"),
    ("tui.select.cancel", &["escape", "ctrl+c"], "Cancel selection"),
    (
        "tui.altScreen.pageUp",
        &["pageUp"],
        "Scroll viewport up one page",
    ),
    (
        "tui.altScreen.pageDown",
        &["pageDown"],
        "Scroll viewport down one page",
    ),
    (
        "tui.altScreen.halfPageUp",
        &[],
        "Scroll viewport up half a page",
    ),
    (
        "tui.altScreen.halfPageDown",
        &[],
        "Scroll viewport down half a page",
    ),
    ("tui.altScreen.lineUp", &[], "Scroll viewport up one line"),
    (
        "tui.altScreen.lineDown",
        &[],
        "Scroll viewport down one line",
    ),
    (
        "tui.altScreen.previousPrompt",
        &["ctrl+shift+up", "ctrl+up"],
        "Jump to previous semantic prompt",
    ),
    (
        "tui.altScreen.nextPrompt",
        &["ctrl+shift+down", "ctrl+down"],
        "Jump to next semantic prompt",
    ),
    (
        "tui.altScreen.search",
        &["ctrl+shift+f"],
        "Search the primary scroll view",
    ),
    (
        "tui.altScreen.searchNext",
        &["enter", "ctrl+g"],
        "Select the next search match",
    ),
    (
        "tui.altScreen.searchPrevious",
        &["shift+enter", "ctrl+shift+g"],
        "Select the previous search match",
    ),
    (
        "tui.altScreen.searchClose",
        &["escape"],
        "Close transcript search",
    ),
    ("tui.altScreen.top", &["home"], "Scroll viewport to top"),
    (
        "tui.altScreen.bottom",
        &["end"],
        "Scroll viewport to bottom",
    ),
];

/// Default TUI keybinding definitions in declaration order.
pub fn tui_keybindings() -> Vec<KeybindingDefinition> {
    DEFAULT_BINDINGS
        .iter()
        .map(|&(id, keys, desc)| KeybindingDefinition::new(id, keys, desc))
        .collect()
}

/// User keybindings in file order: `(id, keys)`, where `None` means "use default".
pub type UserBindings = Vec<(String, Option<Vec<String>>)>;

fn dedup(keys: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for key in keys {
        if !out.contains(key) {
            out.push(key.clone());
        }
    }
    out
}

/// Resolves user overrides over definitions and matches terminal input against bindings.
///
/// Every clone shares the same `KeyContext` cell so keyboard-protocol activation reaches
/// all holders simultaneously.
#[derive(Clone)]
pub struct KeybindingsManager {
    definitions: Vec<KeybindingDefinition>,
    user: UserBindings,
    keys_by_id: Vec<(&'static str, Vec<String>)>,
    ctx: Rc<Cell<KeyContext>>,
}

impl KeybindingsManager {
    pub fn new(
        definitions: Vec<KeybindingDefinition>,
        user: UserBindings,
        ctx: KeyContext,
    ) -> Self {
        let mut manager = KeybindingsManager {
            definitions,
            user,
            keys_by_id: Vec::new(),
            ctx: Rc::new(Cell::new(ctx)),
        };
        manager.rebuild();
        manager
    }

    fn rebuild(&mut self) {
        self.keys_by_id = self
            .definitions
            .iter()
            .map(|def| {
                let override_keys = self
                    .user
                    .iter()
                    .find(|(id, _)| id == def.id)
                    .and_then(|(_, keys)| keys.as_ref());
                (def.id, dedup(override_keys.unwrap_or(&def.default_keys)))
            })
            .collect();
    }

    pub fn set_kitty_active(&self, active: bool) {
        self.ctx.set(KeyContext {
            kitty_active: active,
            ..self.ctx.get()
        });
    }

    pub fn ctx(&self) -> KeyContext {
        self.ctx.get()
    }

    pub fn matches(&self, data: &str, keybinding: &str) -> bool {
        self.get_keys(keybinding)
            .iter()
            .any(|key| matches_key(data, key, self.ctx()))
    }

    pub fn get_keys(&self, keybinding: &str) -> Vec<String> {
        self.keys_by_id
            .iter()
            .find(|(id, _)| *id == keybinding)
            .map_or_else(Vec::new, |(_, keys)| keys.clone())
    }

    pub fn set_user_bindings(&mut self, user: UserBindings) {
        self.user = user;
        self.rebuild();
    }
}
