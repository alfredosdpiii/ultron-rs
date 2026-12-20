//! Anti-Trojan Unicode scanner and Cuckoo-Attack config guard.

use crate::py;
use ultron_json::JsonValue;

const CUCKOO_NPM_SCRIPTS: [&str; 6] = [
    "preinstall",
    "install",
    "postinstall",
    "prepare",
    "prepublish",
    "prepublishOnly",
];

const SHELL_EXEC_PATTERNS: [&str; 14] = [
    "curl ",
    "wget ",
    "bash ",
    "sh -c",
    "| sh",
    "| bash",
    "node -e",
    "python -c",
    "python3 -c",
    "eval ",
    "base64",
    "powershell",
    "$(",
    "http://",
];

const GIT_CONFIG_EXEC_KEYS: [&str; 5] = [
    "fsmonitor",
    "sshcommand",
    "hookspath",
    "credential.helper",
    "core.pager",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InvisibleKind {
    BidiControl,
    TagBlock,
    MidFileBom,
    ZeroWidth,
}

impl InvisibleKind {
    fn label(self) -> &'static str {
        match self {
            Self::BidiControl => "Trojan Source bidi control",
            Self::TagBlock => "Unicode Tag-block stealth char",
            Self::MidFileBom => "mid-file BOM (U+FEFF)",
            Self::ZeroWidth => "invisible zero-width char",
        }
    }
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch as u32,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C
    )
}

fn is_tag_block(ch: char) -> bool {
    matches!(ch as u32, 0xE0000..=0xE007F)
}

fn is_emoji_neighbor(ch: Option<char>) -> bool {
    ch.is_some_and(|neighbor| {
        let code = neighbor as u32;
        (0x1F000..=0x1FAFF).contains(&code)
            || (0x2600..=0x27BF).contains(&code)
            || code == 0xFE0F
            || code == 0xFE0E
    })
}

fn classify_invisible(
    ch: char,
    prev: Option<char>,
    next: Option<char>,
    is_file_start: bool,
) -> Option<InvisibleKind> {
    if is_bidi_control(ch) {
        return Some(InvisibleKind::BidiControl);
    }
    if is_tag_block(ch) {
        return Some(InvisibleKind::TagBlock);
    }
    if ch == '\u{FEFF}' && !is_file_start {
        return Some(InvisibleKind::MidFileBom);
    }
    if matches!(ch, '\u{200B}' | '\u{200C}') {
        return Some(InvisibleKind::ZeroWidth);
    }
    if ch == '\u{200D}' && !is_emoji_neighbor(prev) && !is_emoji_neighbor(next) {
        return Some(InvisibleKind::ZeroWidth);
    }
    None
}

struct LineInvisibleHit {
    line_no: usize,
    count: usize,
    first_cp: u32,
    kind: InvisibleKind,
}

fn scan_line_invisible(line: &str, line_no: usize, char_offset: usize) -> Option<LineInvisibleHit> {
    let chars: Vec<char> = line.chars().collect();
    let mut count = 0usize;
    let mut first: Option<(u32, InvisibleKind)> = None;

    for (idx, &ch) in chars.iter().enumerate() {
        let prev = idx.checked_sub(1).and_then(|pos| chars.get(pos).copied());
        let next = chars.get(idx + 1).copied();
        let is_start = char_offset == 0 && idx == 0;
        if let Some(kind) = classify_invisible(ch, prev, next, is_start) {
            count += 1;
            if first.is_none() {
                first = Some((ch as u32, kind));
            }
        }
    }

    let (first_cp, kind) = first?;
    Some(LineInvisibleHit {
        line_no,
        count,
        first_cp,
        kind,
    })
}

fn scan_all_invisible(text: &str) -> Vec<LineInvisibleHit> {
    let mut hits = Vec::new();
    let mut char_offset = 0usize;

    for (idx, line) in py::splitlines(text, true).iter().enumerate() {
        if let Some(hit) = scan_line_invisible(line, idx + 1, char_offset) {
            hits.push(hit);
        }
        char_offset += line.chars().count();
    }

    hits
}

pub fn check_invisible_unicode(path: &str, content: &str) -> Vec<String> {
    scan_all_invisible(content)
        .into_iter()
        .map(|hit| {
            format!(
                "{path}:{}: loki/trojan-unicode: {} (U+{:04X}, {} hidden char(s) on line) \
                 | Fix: remove invisible or bidi-override characters.",
                hit.line_no,
                hit.kind.label(),
                hit.first_cp,
                hit.count
            )
        })
        .collect()
}

pub fn read_trojan_warning(path: &str, content: &str) -> Option<String> {
    let hits = scan_all_invisible(content);
    let first = hits.first()?;
    let total: usize = hits.iter().map(|hit| hit.count).sum();
    let line_no = first.line_no;
    let label = first.kind.label();
    let codepoint = first.first_cp;
    let summary = format!("{total} invisible Unicode char(s) at line {line_no}");
    Some(format!(
        "loki/trojan-unicode warning on `{path}`: {summary} ({label}, U+{codepoint:04X})"
    ))
}

fn has_shell_exec_pattern(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    SHELL_EXEC_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

fn check_package_json_cuckoo(path: &str, before: &str, after: &str) -> Vec<String> {
    let Ok(JsonValue::Object(after_obj)) = ultron_json::parse(after) else {
        return Vec::new();
    };
    let Some(JsonValue::Object(after_scripts)) = after_obj.get("scripts") else {
        return Vec::new();
    };
    let before_scripts = ultron_json::parse(before).ok().and_then(|val| match val {
        JsonValue::Object(map) => match map.get("scripts") {
            Some(JsonValue::Object(scripts)) => Some(scripts.clone()),
            _ => None,
        },
        _ => None,
    });

    let mut findings = Vec::new();
    for hook in CUCKOO_NPM_SCRIPTS {
        let Some(cmd) = after_scripts.get(hook).and_then(JsonValue::as_str) else {
            continue;
        };
        let prev = before_scripts
            .as_ref()
            .and_then(|scripts| scripts.get(hook))
            .and_then(JsonValue::as_str);
        if prev != Some(cmd) && has_shell_exec_pattern(cmd) {
            findings.push(format!(
                "{path}:1: loki/cuckoo-config: lifecycle script `{hook}` runs shell payload"
            ));
        }
    }

    findings
}

fn check_git_config_cuckoo(path: &str, before: &str, after: &str) -> Vec<String> {
    let mut findings = Vec::new();
    for (idx, line) in py::splitlines(after, false).iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        let matches_key = GIT_CONFIG_EXEC_KEYS
            .iter()
            .any(|key| lower.contains(key) && lower.contains('='));
        if matches_key && !before.contains(line.trim()) {
            findings.push(format!(
                "{path}:{}: loki/cuckoo-config: git config sets command execution key \
                 | Fix: do not modify git execution hooks or credential helpers automatically.",
                idx + 1
            ));
        }
    }
    findings
}

pub fn check_cuckoo_config(path: &str, before: &str, after: &str) -> Vec<String> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with("package.json") {
        return check_package_json_cuckoo(path, before, after);
    }
    if lower.ends_with(".git/config") || lower.ends_with(".gitconfig") {
        return check_git_config_cuckoo(path, before, after);
    }
    if (lower.ends_with("mcp.json") || lower.ends_with(".vscode/tasks.json"))
        && before != after
        && has_shell_exec_pattern(after)
        && !has_shell_exec_pattern(before)
    {
        return vec![format!(
            "{path}:1: loki/cuckoo-config: config introduces shell/network execution payload \
             | Fix: verify external tool commands before persisting config."
        )];
    }
    Vec::new()
}
