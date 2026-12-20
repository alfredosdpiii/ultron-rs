//! Pi's login dialog (`LoginDialogComponent`, modes/interactive/components/login-dialog.ts) and the select prompt a
//! login shows over it (`ExtensionSelectorComponent`), as client-tui-auth.ts `runProviderLogin` drives them: the
//! auth URL or device code a provider's flow reports, its waiting and progress lines, and the text, secret or
//! paste-the-code prompts it asks. The flow itself runs in the client process (the composition root); the dialog
//! only shows its steps and returns what the user answered.

use crate::components::{bold, key_hint, key_text};
use crate::lane::{LoginEvent, LoginPrompt};
use std::rc::Rc;
use theme::{Fg, Theme};
use tui::keybindings::KeybindingsManager;
use tui::{Component, Text};

/// A hyperlinked label (OSC 8 with BEL, as the TypeScript writes it).
fn link(url: &str, label: &str) -> String {
    format!("\x1b]8;;{url}\x07{label}\x1b]8;;\x07")
}

enum Item {
    Spacer,
    /// A styled line with one column of padding (`new Text(text, 1, 0)`).
    Line(String),
    /// The input, where the prompt put it.
    Input,
    /// A submitted answer in the input's place (`> value`, no padding).
    Submitted(String),
}

struct Select {
    message: String,
    options: Vec<(String, String)>,
    index: usize,
}

/// What a key did to the dialog.
#[derive(Debug, PartialEq)]
pub enum DialogAction {
    None,
    /// The prompt's answer (an option id for a select prompt).
    Answer(String),
    /// Esc: the login stops (`Login cancelled`).
    Cancel,
}

pub struct LoginDialog {
    title: String,
    items: Vec<Item>,
    input: tui::input::Input,
    keys: KeybindingsManager,
    secret: bool,
    /// The prompt has no meaningful empty answer (paste-the-code): Enter on an empty input is ignored.
    require_value: bool,
    /// A text prompt waits for its answer.
    waiting: bool,
    select: Option<Select>,
    /// `browserReach()`: `local`, `container` or `ssh`.
    reach: String,
}

impl LoginDialog {
    /// The dialog for signing in to `name` (`Login to <name>`).
    pub fn new(keys: KeybindingsManager, name: &str, reach: &str) -> Self {
        let mut input = tui::input::Input::new(keys.clone());
        input.focused = true;
        LoginDialog {
            title: format!("Login to {name}"),
            items: Vec::new(),
            input,
            keys,
            secret: false,
            require_value: false,
            waiting: false,
            select: None,
            reach: reach.to_string(),
        }
    }

    fn line(&mut self, text: String) {
        self.items.push(Item::Line(text));
    }

    /// A new input, masked for secrets (`createInput`).
    fn reset_input(&mut self, secret: bool) {
        let mut input = if secret {
            tui::input::Input::new(self.keys.clone()).with_options(None, None, None, Some("•"))
        } else {
            tui::input::Input::new(self.keys.clone())
        };
        input.focused = true;
        self.input = input;
        self.secret = secret;
    }

    /// One step the provider's flow reported (`notify`).
    pub fn show_event(&mut self, theme: &Theme, event: &LoginEvent) {
        match event {
            LoginEvent::AuthUrl { url, instructions } => {
                self.items.clear();
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Accent, &link(url, url)));
                self.line(theme.fg(Fg::Dim, &link(url, "Ctrl+click to open")));
                if self.reach != "local" {
                    self.line(theme.fg(Fg::Warning, "Open this address in a browser on your computer."));
                }
                if let Some(instructions) = instructions.as_deref().filter(|_| self.reach == "local") {
                    self.items.push(Item::Spacer);
                    self.line(theme.fg(Fg::Warning, instructions));
                }
            }
            LoginEvent::DeviceCode {
                user_code,
                verification_uri,
            } => {
                self.items.clear();
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Accent, &link(verification_uri, verification_uri)));
                self.line(theme.fg(Fg::Dim, &link(verification_uri, "Ctrl+click to open")));
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Warning, &format!("Enter code: {user_code}")));
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Dim, "Waiting for authentication..."));
                let hint = self.hint(theme, "tui.select.cancel", "to cancel");
                self.line(format!("({hint})"));
            }
            LoginEvent::Info { message, links } => {
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Text, message));
                for (label, url) in links {
                    let text = match label {
                        Some(label) => format!("{label}: {url}"),
                        None => url.clone(),
                    };
                    self.line(theme.fg(Fg::Accent, &link(url, &text)));
                }
            }
            LoginEvent::Progress(message) => self.line(theme.fg(Fg::Dim, message)),
        }
    }

    fn hint(&self, theme: &Theme, keybinding: &str, description: &str) -> String {
        key_hint(theme, &key_text(&self.keys, keybinding), description)
    }

    /// A question the provider's flow asks (`prompt`).
    pub fn show_prompt(&mut self, theme: &Theme, prompt: &LoginPrompt) {
        match prompt {
            LoginPrompt::Select { message, options } => {
                self.select = Some(Select {
                    message: message.clone(),
                    options: options.clone(),
                    index: 0,
                });
            }
            LoginPrompt::ManualCode { message } => {
                if self.secret {
                    self.reset_input(false);
                }
                self.require_value = true;
                self.input.set_value("");
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Dim, message));
                let color = if self.reach == "local" { Fg::Dim } else { Fg::Warning };
                self.line(theme.fg(color, &config::browser::unreachable_callback_hint(&self.reach)));
                self.items.push(Item::Input);
                let hint = self.hint(theme, "tui.select.cancel", "to cancel");
                self.line(format!("({hint})"));
                self.waiting = true;
            }
            LoginPrompt::Text {
                message,
                placeholder,
                secret,
            } => {
                if *secret != self.secret {
                    self.reset_input(*secret);
                }
                self.require_value = false;
                self.items.push(Item::Spacer);
                self.line(theme.fg(Fg::Text, message));
                if let Some(placeholder) = placeholder {
                    self.line(theme.fg(Fg::Dim, &format!("e.g., {placeholder}")));
                }
                self.items.push(Item::Input);
                let cancel = self.hint(theme, "tui.select.cancel", "to cancel,");
                let confirm = self.hint(theme, "tui.select.confirm", "to submit");
                self.line(format!("({cancel} {confirm})"));
                self.input.set_value("");
                self.waiting = true;
            }
        }
    }

    fn handle_select_input(&mut self, data: &str) -> DialogAction {
        let Some(select) = self.select.as_mut() else {
            return DialogAction::None;
        };
        if self.keys.matches(data, "tui.select.up") || data == "k" {
            select.index = select.index.saturating_sub(1);
            return DialogAction::None;
        }
        if self.keys.matches(data, "tui.select.down") || data == "j" {
            select.index = (select.index + 1).min(select.options.len().saturating_sub(1));
            return DialogAction::None;
        }
        if self.keys.matches(data, "tui.select.confirm") || data == "\n" {
            if let Some((id, _)) = select.options.get(select.index) {
                let id = id.clone();
                self.select = None;
                return DialogAction::Answer(id);
            }
            return DialogAction::None;
        }
        if self.keys.matches(data, "tui.select.cancel") {
            self.select = None;
            return DialogAction::Cancel;
        }
        DialogAction::None
    }

    fn submit_text_input(&mut self) -> DialogAction {
        let value = self.input.value().to_string();
        if self.require_value && value.trim().is_empty() {
            return DialogAction::None;
        }
        let shown = if self.secret {
            "•".repeat(value.chars().count().min(12))
        } else {
            value.clone()
        };
        for item in self.items.iter_mut() {
            if matches!(item, Item::Input) {
                *item = Item::Submitted(shown.clone());
            }
        }
        self.waiting = false;
        DialogAction::Answer(value)
    }

    pub fn handle_input(&mut self, data: &str) -> DialogAction {
        if self.select.is_some() {
            return self.handle_select_input(data);
        }
        if self.keys.matches(data, "tui.select.cancel") {
            return DialogAction::Cancel;
        }
        if self.waiting && self.keys.matches(data, "tui.select.confirm") {
            return self.submit_text_input();
        }
        self.input.handle_input(data);
        DialogAction::None
    }

    /// `LoginDialogComponent.handleMouse` (a `Container`: border, title, the content, border): the input's row goes
    /// to the `Input` (a press moves its cursor); the selector shown in the dialog's place takes no mouse
    /// (`ExtensionSelectorComponent` renders text rows only).
    pub fn handle_mouse(&mut self, theme: &Rc<Theme>, event: &tui::mouse::MouseEvent) -> Option<tui::mouse::MouseResult> {
        if self.select.is_some() {
            return None;
        }
        let width = event.width;
        let text = |s: &str| Text::new(s, 1, 0, None).render(width).len() as i64;
        let mut top = 1 + text(&theme.fg(Fg::Accent, &bold(&self.title)));
        for item in &self.items {
            let rows = match item {
                Item::Spacer => 1,
                Item::Line(line) => text(line),
                Item::Submitted(value) => Text::new(&format!("> {value}"), 0, 0, None).render(width).len() as i64,
                Item::Input => {
                    let rows = self.input.render(width).len() as i64;
                    if event.y >= top && event.y < top + rows {
                        let local = tui::mouse::MouseEvent {
                            y: event.y - top,
                            ..*event
                        };
                        return self.input.handle_mouse(&local);
                    }
                    rows
                }
            };
            top += rows;
        }
        None
    }

    pub fn render(&mut self, theme: &Rc<Theme>, width: usize) -> Vec<String> {
        let border = theme.fg(Fg::Border, &"─".repeat(width.max(1)));
        let text = |s: &str| Text::new(s, 1, 0, None).render(width);
        let mut lines = vec![border.clone()];
        if let Some(select) = &self.select {
            lines.push(String::new());
            lines.extend(text(&theme.fg(Fg::Accent, &bold(&select.message))));
            lines.push(String::new());
            for (index, (_, label)) in select.options.iter().enumerate() {
                let row = if index == select.index {
                    format!("{}{}", theme.fg(Fg::Accent, "→ "), theme.fg(Fg::Accent, label))
                } else {
                    format!("  {}", theme.fg(Fg::Text, label))
                };
                lines.extend(text(&row));
            }
            lines.push(String::new());
            let navigate = key_hint(theme, "↑↓", "navigate");
            let select_hint = self.hint(theme, "tui.select.confirm", "select");
            let cancel = self.hint(theme, "tui.select.cancel", "cancel");
            lines.extend(text(&format!("{navigate}  {select_hint}  {cancel}")));
            lines.push(String::new());
            lines.push(border);
            return lines;
        }
        lines.extend(text(&theme.fg(Fg::Accent, &bold(&self.title))));
        for item in &self.items {
            match item {
                Item::Spacer => lines.push(String::new()),
                Item::Line(line) => lines.extend(text(line)),
                Item::Input => lines.extend(self.input.render(width)),
                Item::Submitted(value) => lines.extend(Text::new(&format!("> {value}"), 0, 0, None).render(width)),
            }
        }
        lines.push(border);
        lines
    }
}
