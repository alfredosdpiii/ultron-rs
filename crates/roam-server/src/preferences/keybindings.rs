//! KeyChord normalization (macOS vs Windows/Linux), reserved browser/OS key guard,
//! `keybindings.json` JSONC parser, restricted-control enforcement, and deterministic
//! layer resolution (`defaults < personal overrides < keybindings.json`).

use crate::identity::PersonRole;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommandScope {
    Global,
    Pane,
    Palette,
    Modal,
}

impl CommandScope {
    pub fn rank(self) -> u8 {
        match self {
            Self::Global => 1,
            Self::Pane => 2,
            Self::Palette => 3,
            Self::Modal => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyPlatform {
    Mac,
    WindowsLinux,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDefault {
    pub id: String,
    pub title: String,
    pub scope: CommandScope,
    #[serde(default)]
    pub default_chords: Vec<String>,
    #[serde(default)]
    pub allow_in_editable: bool,
    #[serde(default)]
    pub restricted: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeybindingChange {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
}

pub type KeybindingsLayerMap = BTreeMap<String, KeybindingChange>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeybindingConflict {
    pub chord: String,
    pub scope: CommandScope,
    pub commands: Vec<String>,
    pub winner: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBinding {
    pub command_id: String,
    pub scope: CommandScope,
    pub chords: Vec<String>,
    pub allow_in_editable: bool,
    pub restricted: bool,
    pub customized: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedKeybindings {
    pub bindings: Vec<ResolvedBinding>,
    pub conflicts: Vec<KeybindingConflict>,
}

#[derive(Clone, Debug, Default)]
pub struct RestrictedControlPolicy {
    pub restricted_commands: BTreeSet<String>,
}

impl RestrictedControlPolicy {
    pub fn from_catalog(catalog: &[CommandDefault]) -> Self {
        let restricted_commands = catalog
            .iter()
            .filter(|cmd| cmd.restricted)
            .map(|cmd| cmd.id.clone())
            .collect();
        Self { restricted_commands }
    }

    pub fn check_change(&self, role: PersonRole, command_id: &str) -> Result<(), String> {
        if self.restricted_commands.contains(command_id) && role != PersonRole::Owner {
            return Err(format!(
                "command `{command_id}` is a restricted control and can only be rebound by an owner"
            ));
        }
        Ok(())
    }
}

/// Built-in default command catalog shared by server validation and web shell.
pub fn default_command_catalog() -> Vec<CommandDefault> {
    vec![
        CommandDefault {
            id: "pi.commands.palette".to_owned(),
            title: "Open command palette".to_owned(),
            scope: CommandScope::Global,
            default_chords: vec!["mod+k".to_owned()],
            allow_in_editable: true,
            restricted: false,
        },
        CommandDefault {
            id: "pi.preferences.open".to_owned(),
            title: "Open your settings".to_owned(),
            scope: CommandScope::Global,
            default_chords: vec!["mod+,".to_owned()],
            allow_in_editable: false,
            restricted: false,
        },
        CommandDefault {
            id: "pi.commands.quick-action".to_owned(),
            title: "Run quick action".to_owned(),
            scope: CommandScope::Global,
            default_chords: vec!["alt+p".to_owned()],
            allow_in_editable: false,
            restricted: false,
        },
        CommandDefault {
            id: "pi.navigation.home".to_owned(),
            title: "Go to Home".to_owned(),
            scope: CommandScope::Global,
            default_chords: vec!["alt+h".to_owned()],
            allow_in_editable: false,
            restricted: false,
        },
        CommandDefault {
            id: "pi.pane.focus-next".to_owned(),
            title: "Focus next pane".to_owned(),
            scope: CommandScope::Pane,
            default_chords: vec!["alt+]".to_owned()],
            allow_in_editable: false,
            restricted: false,
        },
        CommandDefault {
            id: "pi.modal.close".to_owned(),
            title: "Close modal".to_owned(),
            scope: CommandScope::Modal,
            default_chords: vec!["escape".to_owned()],
            allow_in_editable: true,
            restricted: false,
        },
        CommandDefault {
            id: "pi.admin.revoke-all".to_owned(),
            title: "Revoke all sign-ins".to_owned(),
            scope: CommandScope::Global,
            default_chords: vec![],
            allow_in_editable: false,
            restricted: true,
        },
    ]
}

#[derive(Default)]
struct ModifierFlags {
    has_mod: bool,
    has_ctrl: bool,
    has_alt: bool,
    has_shift: bool,
    has_meta: bool,
}

impl ModifierFlags {
    fn apply_token(&mut self, token: &str) -> bool {
        match token {
            "mod" | "cmdorctrl" | "primary" => self.has_mod = true,
            "ctrl" | "control" => self.has_ctrl = true,
            "alt" | "option" | "opt" => self.has_alt = true,
            "shift" => self.has_shift = true,
            "meta" | "cmd" | "command" | "super" | "win" => self.has_meta = true,
            _ => return false,
        }
        true
    }

    fn format_with(&self, key: &str) -> String {
        let mut parts = Vec::with_capacity(6);
        if self.has_mod {
            parts.push("mod");
        }
        if self.has_ctrl {
            parts.push("ctrl");
        }
        if self.has_alt {
            parts.push("alt");
        }
        if self.has_shift {
            parts.push("shift");
        }
        if self.has_meta {
            parts.push("meta");
        }
        parts.push(key);
        parts.join("+")
    }
}

fn canonical_key_name(token: &str) -> String {
    match token {
        "esc" => "escape".to_owned(),
        "return" => "enter".to_owned(),
        "spacebar" | " " => "space".to_owned(),
        "comma" => ",".to_owned(),
        "period" => ".".to_owned(),
        "plus" => "+".to_owned(),
        "arrowup" | "up" => "arrowup".to_owned(),
        "arrowdown" | "down" => "arrowdown".to_owned(),
        "arrowleft" | "left" => "arrowleft".to_owned(),
        "arrowright" | "right" => "arrowright".to_owned(),
        other => other.to_owned(),
    }
}

/// Normalizes a chord string into canonical modifier order: `mod+ctrl+alt+shift+meta+<key>`.
pub fn normalize_chord(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("key chord cannot be empty".to_owned());
    }

    let mut mods = ModifierFlags::default();
    let mut key: Option<String> = None;

    for part in trimmed.split('+') {
        let token = part.trim().to_ascii_lowercase();
        if token.is_empty() {
            return Err(format!("invalid empty token in key chord `{raw}`"));
        }
        if mods.apply_token(&token) {
            continue;
        }
        if key.is_some() {
            return Err(format!("multiple non-modifier keys in chord `{raw}`"));
        }
        key = Some(canonical_key_name(&token));
    }

    let final_key = key.ok_or_else(|| format!("key chord `{raw}` must include a non-modifier key"))?;
    Ok(mods.format_with(&final_key))
}

/// Resolves platform-agnostic `mod` into `meta` (macOS) or `ctrl` (Windows/Linux).
pub fn resolve_chord_for_platform(chord: &str, platform: KeyPlatform) -> Result<String, String> {
    let normalized = normalize_chord(chord)?;
    let replaced = match platform {
        KeyPlatform::Mac => normalized.replace("mod+", "meta+"),
        KeyPlatform::WindowsLinux => normalized.replace("mod+", "ctrl+"),
    };
    normalize_chord(&replaced)
}

/// Returns `true` if `chord` is reserved by the browser or OS and must not be bound.
pub fn is_reserved_chord(chord: &str) -> bool {
    let Ok(norm) = normalize_chord(chord) else {
        return true;
    };
    matches!(
        norm.as_str(),
        "mod+w"
            | "mod+t"
            | "mod+n"
            | "mod+r"
            | "mod+l"
            | "mod+q"
            | "mod+shift+n"
            | "mod+shift+t"
            | "ctrl+w"
            | "ctrl+t"
            | "ctrl+n"
            | "ctrl+r"
            | "ctrl+l"
            | "ctrl+q"
            | "meta+w"
            | "meta+t"
            | "meta+n"
            | "meta+r"
            | "meta+l"
            | "meta+q"
            | "meta+tab"
            | "alt+f4"
            | "f5"
            | "f12"
    )
}

/// Strips `//` line comments outside string literals so JSONC `keybindings.json` files parse cleanly.
fn strip_jsonc_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            escaped = !escaped && b == b'\\';
            if !escaped && b == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_string = true;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn strip_jsonc_comments(raw: &str) -> String {
    raw.lines().map(strip_jsonc_line_comment).collect::<Vec<_>>().join("\n")
}

fn validate_change_entry(change: &KeybindingChange) -> Result<KeybindingChange, String> {
    let mut add = Vec::new();
    for chord in &change.add {
        let norm = normalize_chord(chord)?;
        if is_reserved_chord(&norm) {
            return Err(format!("key chord `{norm}` is reserved by the browser or OS"));
        }
        if !add.contains(&norm) {
            add.push(norm);
        }
    }
    let mut remove = Vec::new();
    for chord in &change.remove {
        let norm = normalize_chord(chord)?;
        if !remove.contains(&norm) {
            remove.push(norm);
        }
    }
    Ok(KeybindingChange { add, remove })
}

/// Validates and normalizes every chord in a `KeybindingsLayerMap`, rejecting reserved keys and restricted controls.
pub fn validate_layer_map(
    raw_map: &KeybindingsLayerMap,
    role: PersonRole,
    policy: &RestrictedControlPolicy,
) -> Result<KeybindingsLayerMap, String> {
    let mut clean = KeybindingsLayerMap::new();
    for (command_id, change) in raw_map {
        if command_id.trim().is_empty() {
            return Err("command id cannot be empty".to_owned());
        }
        policy.check_change(role, command_id)?;
        clean.insert(command_id.clone(), validate_change_entry(change)?);
    }
    Ok(clean)
}

/// Parses and validates a `keybindings.json` (or JSONC) document.
pub fn parse_keybindings_json(
    raw: &str,
    role: PersonRole,
    policy: &RestrictedControlPolicy,
) -> Result<KeybindingsLayerMap, String> {
    let stripped = strip_jsonc_comments(raw);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Ok(KeybindingsLayerMap::new());
    }
    let parsed: KeybindingsLayerMap =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid keybindings.json: {e}"))?;
    validate_layer_map(&parsed, role, policy)
}

fn apply_change_to_chords(chords: &mut Vec<String>, change: &KeybindingChange) {
    for rem in &change.remove {
        if let Ok(norm) = normalize_chord(rem) {
            chords.retain(|c| c != &norm);
        }
    }
    for add in &change.add {
        let Ok(norm) = normalize_chord(add) else {
            continue;
        };
        if !is_reserved_chord(&norm) && !chords.contains(&norm) {
            chords.push(norm);
        }
    }
}

fn resolve_command_binding(
    cmd: &CommandDefault,
    personal: &KeybindingsLayerMap,
    keybindings_json: &KeybindingsLayerMap,
) -> ResolvedBinding {
    let mut chords: Vec<String> = cmd
        .default_chords
        .iter()
        .filter_map(|c| normalize_chord(c).ok())
        .collect();
    let mut customized = false;

    for layer in [personal, keybindings_json] {
        if let Some(change) = layer.get(&cmd.id) {
            customized = true;
            apply_change_to_chords(&mut chords, change);
        }
    }

    ResolvedBinding {
        command_id: cmd.id.clone(),
        scope: cmd.scope,
        chords,
        allow_in_editable: cmd.allow_in_editable,
        restricted: cmd.restricted,
        customized,
    }
}

/// Resolves effective bindings in strict layer precedence:
/// `defaults < personal overrides < keybindings.json`, and computes deterministic conflict diagnostics.
pub fn resolve_keybindings(
    catalog: &[CommandDefault],
    personal: &KeybindingsLayerMap,
    keybindings_json: &KeybindingsLayerMap,
) -> ResolvedKeybindings {
    let mut bindings = Vec::with_capacity(catalog.len());
    let mut claims: BTreeMap<(CommandScope, String), Vec<String>> = BTreeMap::new();

    for cmd in catalog {
        let resolved = resolve_command_binding(cmd, personal, keybindings_json);
        for chord in &resolved.chords {
            claims
                .entry((resolved.scope, chord.clone()))
                .or_default()
                .push(resolved.command_id.clone());
        }
        bindings.push(resolved);
    }

    let conflicts = claims
        .into_iter()
        .filter_map(|((scope, chord), mut commands)| {
            if commands.len() <= 1 {
                return None;
            }
            commands.sort();
            let winner = commands[0].clone();
            Some(KeybindingConflict {
                reason: format!(
                    "multiple commands bound to `{chord}` in scope `{scope:?}`; `{winner}` wins by deterministic lexical tie-break"
                ),
                chord,
                scope,
                commands,
                winner,
            })
        })
        .collect();

    ResolvedKeybindings { bindings, conflicts }
}
