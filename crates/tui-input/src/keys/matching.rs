//! Matches raw terminal input sequences against named key identifiers such as `ctrl+shift+p`.

use super::{
    ALT, CTRL, DELETE, DOWN, END, HOME, INSERT, KeyContext, LEFT, LOCK_MASK, PAGE_DOWN, PAGE_UP,
    RIGHT, SHIFT, SUPER, UP, is_symbol, normalize_kitty_functional, parse_kitty,
    parse_modify_other_keys,
};

const ESCAPE: i64 = 27;
const TAB: i64 = 9;
const ENTER: i64 = 13;
const SPACE: i64 = 32;
const BACKSPACE: i64 = 127;
const KP_ENTER: i64 = 57414;

const LEGACY_SEQUENCES: &[(&str, &[&str])] = &[
    ("up", &["\x1b[A", "\x1bOA"]),
    ("down", &["\x1b[B", "\x1bOB"]),
    ("right", &["\x1b[C", "\x1bOC"]),
    ("left", &["\x1b[D", "\x1bOD"]),
    ("home", &["\x1b[H", "\x1bOH", "\x1b[1~", "\x1b[7~"]),
    ("end", &["\x1b[F", "\x1bOF", "\x1b[4~", "\x1b[8~"]),
    ("insert", &["\x1b[2~"]),
    ("delete", &["\x1b[3~"]),
    ("pageup", &["\x1b[5~", "\x1b[[5~"]),
    ("pagedown", &["\x1b[6~", "\x1b[[6~"]),
    ("clear", &["\x1b[E", "\x1bOE"]),
    ("f1", &["\x1bOP", "\x1b[11~", "\x1b[[A"]),
    ("f2", &["\x1bOQ", "\x1b[12~", "\x1b[[B"]),
    ("f3", &["\x1bOR", "\x1b[13~", "\x1b[[C"]),
    ("f4", &["\x1bOS", "\x1b[14~", "\x1b[[D"]),
    ("f5", &["\x1b[15~", "\x1b[[E"]),
    ("f6", &["\x1b[17~"]),
    ("f7", &["\x1b[18~"]),
    ("f8", &["\x1b[19~"]),
    ("f9", &["\x1b[20~"]),
    ("f10", &["\x1b[21~"]),
    ("f11", &["\x1b[23~"]),
    ("f12", &["\x1b[24~"]),
];

const LEGACY_MODIFIED_SEQUENCES: &[(&str, &str, &str)] = &[
    ("up", "\x1b[a", "\x1bOa"),
    ("down", "\x1b[b", "\x1bOb"),
    ("right", "\x1b[c", "\x1bOc"),
    ("left", "\x1b[d", "\x1bOd"),
    ("clear", "\x1b[e", "\x1bOe"),
    ("insert", "\x1b[2$", "\x1b[2^"),
    ("delete", "\x1b[3$", "\x1b[3^"),
    ("pageup", "\x1b[5$", "\x1b[5^"),
    ("pagedown", "\x1b[6$", "\x1b[6^"),
    ("home", "\x1b[7$", "\x1b[7^"),
    ("end", "\x1b[8$", "\x1b[8^"),
];

const FUNCTIONAL_KEYS: &[(&str, i64)] = &[
    ("insert", INSERT),
    ("delete", DELETE),
    ("home", HOME),
    ("end", END),
    ("pageup", PAGE_UP),
    ("pagedown", PAGE_DOWN),
];

const F_KEYS: &[&str] = &[
    "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12",
];

fn legacy(key: &str) -> &'static [&'static str] {
    for &(entry_key, seqs) in LEGACY_SEQUENCES {
        if entry_key == key {
            return seqs;
        }
    }
    &[]
}

fn legacy_modified(data: &str, key: &str, modifier: u32) -> bool {
    for &(entry_key, shift_seq, ctrl_seq) in LEGACY_MODIFIED_SEQUENCES {
        if entry_key == key {
            return (modifier == SHIFT && data == shift_seq)
                || (modifier == CTRL && data == ctrl_seq);
        }
    }
    false
}

fn shifted_identity(codepoint: i64, modifier: u32) -> i64 {
    if (modifier & !LOCK_MASK) & SHIFT != 0 && (65..=90).contains(&codepoint) {
        codepoint + 32
    } else {
        codepoint
    }
}

fn kitty(data: &str, expected_cp: i64, expected_mod: u32) -> bool {
    let Some(parsed) = parse_kitty(data) else {
        return false;
    };
    if parsed.modifier & !LOCK_MASK != expected_mod & !LOCK_MASK {
        return false;
    }
    let norm = normalize_kitty_functional(parsed.codepoint);
    let actual_cp = shifted_identity(norm, parsed.modifier);
    let expected_norm = normalize_kitty_functional(expected_cp);
    if actual_cp == shifted_identity(expected_norm, expected_mod) {
        return true;
    }
    parsed.base_layout == Some(expected_cp)
        && !(97..=122).contains(&actual_cp)
        && !is_symbol(actual_cp)
}

fn modify_other_keys(data: &str, expected_cp: i64, expected_mod: u32) -> bool {
    parse_modify_other_keys(data) == Some((expected_cp, expected_mod))
}

fn printable_modify_other_keys(data: &str, expected_cp: i64, expected_mod: u32) -> bool {
    if expected_mod == 0 {
        return false;
    }
    match parse_modify_other_keys(data) {
        Some((codepoint, modifier)) if modifier == expected_mod => {
            shifted_identity(codepoint, modifier) == shifted_identity(expected_cp, expected_mod)
        }
        _ => false,
    }
}

fn raw_backspace(data: &str, expected_mod: u32, ctx: KeyContext) -> bool {
    match data {
        "\x7f" => expected_mod == 0,
        "\x08" => expected_mod == if ctx.windows_terminal { CTRL } else { 0 },
        _ => false,
    }
}

fn raw_ctrl_char(key: char) -> Option<char> {
    match key {
        'a'..='z' | '[' | '\\' | ']' | '_' => Some(char::from(key as u8 & 0x1f)),
        '-' => Some('\x1f'),
        _ => None,
    }
}

fn parse_key_id(key_id: &str) -> Option<(String, u32)> {
    let lower = key_id.to_lowercase();
    let parts: Vec<&str> = lower.split('+').collect();
    let key = parts[parts.len() - 1];
    if key.is_empty() {
        return None;
    }
    let mut modifier = 0;
    let table = [
        ("shift", SHIFT),
        ("alt", ALT),
        ("ctrl", CTRL),
        ("super", SUPER),
    ];
    for (name, bit) in table {
        if parts.contains(&name) {
            modifier |= bit;
        }
    }
    Some((key.to_string(), modifier))
}

fn match_functional(data: &str, key: &str, modifier: u32, codepoint: i64) -> bool {
    if modifier == 0 {
        legacy(key).contains(&data) || kitty(data, codepoint, 0)
    } else {
        legacy_modified(data, key, modifier) || kitty(data, codepoint, modifier)
    }
}

fn match_table_key(data: &str, key: &str, modifier: u32) -> Option<bool> {
    for &(name, codepoint) in FUNCTIONAL_KEYS {
        if name == key {
            return Some(match_functional(data, key, modifier, codepoint));
        }
    }
    if F_KEYS.contains(&key) {
        return Some(modifier == 0 && legacy(key).contains(&data));
    }
    None
}

fn match_space(data: &str, modifier: u32, kitty_active: bool) -> bool {
    let legacy_mod = (modifier == CTRL && data == "\0") || (modifier == ALT && data == "\x1b ");
    if !kitty_active && legacy_mod {
        return true;
    }
    (modifier == 0 && data == " ")
        || kitty(data, SPACE, modifier)
        || modify_other_keys(data, SPACE, modifier)
}

fn match_tab(data: &str, modifier: u32) -> bool {
    match modifier {
        SHIFT => {
            data == "\x1b[Z" || kitty(data, TAB, SHIFT) || modify_other_keys(data, TAB, SHIFT)
        }
        0 => data == "\t" || kitty(data, TAB, 0),
        _ => kitty(data, TAB, modifier) || modify_other_keys(data, TAB, modifier),
    }
}

fn match_enter_legacy(data: &str, modifier: u32, kitty_active: bool) -> bool {
    match modifier {
        SHIFT => kitty_active && (data == "\x1b\r" || data == "\n"),
        ALT => !kitty_active && data == "\x1b\r",
        0 => data == "\r" || (!kitty_active && data == "\n") || data == "\x1bOM",
        _ => false,
    }
}

fn match_enter(data: &str, modifier: u32, kitty_active: bool) -> bool {
    let matched = match_enter_legacy(data, modifier, kitty_active)
        || kitty(data, ENTER, modifier)
        || kitty(data, KP_ENTER, modifier);
    if matched {
        return true;
    }
    modifier != 0 && modify_other_keys(data, ENTER, modifier)
}

fn raw_alt_backspace(data: &str) -> bool {
    data == "\x1b\x7f" || data == "\x1b\x08"
}

fn match_backspace(data: &str, modifier: u32, ctx: KeyContext) -> bool {
    let raw = match modifier {
        ALT => raw_alt_backspace(data),
        CTRL | 0 => raw_backspace(data, modifier, ctx),
        _ => false,
    };
    raw || kitty(data, BACKSPACE, modifier) || modify_other_keys(data, BACKSPACE, modifier)
}

fn match_editing_key(data: &str, key: &str, modifier: u32, ctx: KeyContext) -> Option<bool> {
    Some(match key {
        "escape" | "esc" => {
            modifier == 0
                && (data == "\x1b"
                    || kitty(data, ESCAPE, 0)
                    || modify_other_keys(data, ESCAPE, 0))
        }
        "space" => match_space(data, modifier, ctx.kitty_active),
        "tab" => match_tab(data, modifier),
        "enter" | "return" => match_enter(data, modifier, ctx.kitty_active),
        "backspace" => match_backspace(data, modifier, ctx),
        _ => return None,
    })
}

fn horizontal_spec(key: &str) -> (i64, &'static str, &'static str, &'static str, &'static str) {
    if key == "left" {
        (LEFT, "\x1b[1;3D", "\x1bB", "\x1bb", "\x1b[1;5D")
    } else {
        (RIGHT, "\x1b[1;3C", "\x1bF", "\x1bf", "\x1b[1;5C")
    }
}

fn match_horizontal_arrow(data: &str, key: &str, modifier: u32, kitty_active: bool) -> bool {
    let (codepoint, alt_csi, alt_upper, alt_lower, ctrl_csi) = horizontal_spec(key);
    match modifier {
        ALT => {
            data == alt_csi
                || (!kitty_active && data == alt_upper)
                || data == alt_lower
                || kitty(data, codepoint, ALT)
        }
        CTRL => data == ctrl_csi || match_functional(data, key, modifier, codepoint),
        _ => match_functional(data, key, modifier, codepoint),
    }
}

fn match_clear_key(data: &str, modifier: u32) -> bool {
    if modifier == 0 {
        legacy("clear").contains(&data)
    } else {
        legacy_modified(data, "clear", modifier)
    }
}

fn match_vertical_arrow(data: &str, key: &str, modifier: u32) -> bool {
    let (seq, codepoint) = if key == "up" {
        ("\x1bp", UP)
    } else {
        ("\x1bn", DOWN)
    };
    if modifier == ALT {
        return data == seq || kitty(data, codepoint, ALT);
    }
    match_functional(data, key, modifier, codepoint)
}

fn match_nav_key(data: &str, key: &str, modifier: u32, kitty_active: bool) -> Option<bool> {
    match key {
        "clear" => Some(match_clear_key(data, modifier)),
        "up" | "down" => Some(match_vertical_arrow(data, key, modifier)),
        "left" | "right" => Some(match_horizontal_arrow(data, key, modifier, kitty_active)),
        _ => None,
    }
}

fn single_matchable_char(key: &str) -> Option<char> {
    let mut chars = key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if ch.is_ascii_lowercase() || ch.is_ascii_digit() || is_symbol(ch as i64) {
        Some(ch)
    } else {
        None
    }
}

fn esc_ctrl_matches(data: &str, ctrl_ch: char) -> bool {
    data.strip_prefix('\x1b')
        .is_some_and(|rest| rest.len() == 1 && rest.starts_with(ctrl_ch))
}

fn ctrl_matches(data: &str, ctrl_ch: char) -> bool {
    data.len() == 1 && data.starts_with(ctrl_ch)
}

fn match_printable_ctrl(data: &str, ch: char, modifier: u32, kitty_active: bool) -> bool {
    let Some(ctrl_ch) = raw_ctrl_char(ch) else {
        return false;
    };
    let esc_ctrl = modifier == CTRL + ALT && !kitty_active && esc_ctrl_matches(data, ctrl_ch);
    esc_ctrl || (modifier == CTRL && ctrl_matches(data, ctrl_ch))
}

fn match_printable_alt_or_shift(
    data: &str,
    key: &str,
    ch: char,
    modifier: u32,
    kitty_active: bool,
) -> bool {
    let alt_match = modifier == ALT && !kitty_active && data.strip_prefix('\x1b') == Some(key);
    let shift_match = modifier == SHIFT && ch.is_ascii_lowercase() && data == key.to_uppercase();
    alt_match || shift_match
}

fn match_printable_legacy_mod(
    data: &str,
    key: &str,
    ch: char,
    modifier: u32,
    kitty_active: bool,
) -> bool {
    match_printable_ctrl(data, ch, modifier, kitty_active)
        || match_printable_alt_or_shift(data, key, ch, modifier, kitty_active)
}

fn match_printable_key(data: &str, key: &str, modifier: u32, kitty_active: bool) -> bool {
    let Some(ch) = single_matchable_char(key) else {
        return false;
    };
    if match_printable_legacy_mod(data, key, ch, modifier, kitty_active) {
        return true;
    }
    let codepoint = ch as i64;
    if modifier == 0 {
        return data == key || kitty(data, codepoint, 0);
    }
    kitty(data, codepoint, modifier) || printable_modify_other_keys(data, codepoint, modifier)
}

/// True when `data` matches `key_id` (`escape`, `ctrl+c`, `shift+enter`, `alt+left`, `super+k`).
pub fn matches_key(data: &str, key_id: &str, ctx: KeyContext) -> bool {
    let Some((key, modifier)) = parse_key_id(key_id) else {
        return false;
    };
    if let Some(res) = match_editing_key(data, &key, modifier, ctx) {
        return res;
    }
    if let Some(res) = match_table_key(data, &key, modifier) {
        return res;
    }
    if let Some(res) = match_nav_key(data, &key, modifier, ctx.kitty_active) {
        return res;
    }
    match_printable_key(data, &key, modifier, ctx.kitty_active)
}
