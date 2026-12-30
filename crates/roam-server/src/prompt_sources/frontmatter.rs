use super::discovery::DiscoveredTemplate;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frontmatter {
    pub fields: BTreeMap<String, String>,
    pub body: String,
}

pub fn parse_frontmatter(raw: &str) -> Frontmatter {
    let stripped = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let normalized = stripped.replace("\r\n", "\n").replace('\r', "\n");
    let Some((header, body)) = split_frontmatter_fence(&normalized) else {
        return Frontmatter {
            fields: BTreeMap::new(),
            body: normalized,
        };
    };
    Frontmatter {
        fields: parse_frontmatter_fields(&header),
        body,
    }
}

fn split_frontmatter_fence(normalized: &str) -> Option<(Vec<&str>, String)> {
    let mut lines = normalized.lines();
    if lines.next() != Some("---") {
        return None;
    }
    let mut header = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_body = false;
    for line in lines {
        if !in_body && line.trim() == "---" {
            in_body = true;
            continue;
        }
        if in_body {
            body_lines.push(line);
        } else {
            header.push(line);
        }
    }
    in_body.then(|| (header, body_lines.join("\n")))
}

fn parse_frontmatter_fields(lines: &[&str]) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    let mut idx = 0usize;
    while idx < lines.len() {
        let line = lines[idx];
        idx += 1;
        if is_skippable_fm_line(line) {
            continue;
        }
        let Some((key_raw, val_raw)) = line.split_once(':') else {
            continue;
        };
        let key = key_raw.trim().to_owned();
        let trimmed = val_raw.trim();
        if trimmed == "|" || trimmed == ">" {
            let (val, next_idx) = collect_block_scalar(lines, idx, trimmed == ">");
            fields.insert(key, val);
            idx = next_idx;
        } else {
            fields.insert(key, strip_quotes(trimmed));
        }
    }
    fields
}

fn is_skippable_fm_line(line: &str) -> bool {
    line.trim().is_empty() || line.starts_with([' ', '\t']) || line.trim_start().starts_with('#')
}

fn collect_block_scalar(lines: &[&str], start: usize, fold: bool) -> (String, usize) {
    let mut block = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let l = lines[i];
        if l.starts_with([' ', '\t']) {
            block.push(l.trim());
        } else if l.trim().is_empty() {
            block.push("");
        } else {
            break;
        }
        i += 1;
    }
    let sep = if fold { " " } else { "\n" };
    (block.join(sep).trim().to_owned(), i)
}

pub fn strip_quotes(val: &str) -> String {
    for q in ['"', '\''] {
        if let Some(inner) = val.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            return inner.to_owned();
        }
    }
    val.to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateExpansion {
    pub matched: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    pub text: String,
    pub args: Vec<String>,
}

#[derive(Default)]
struct ArgSplitState {
    quote: Option<char>,
    escaped: bool,
    active: bool,
    cur: String,
    out: Vec<String>,
}

impl ArgSplitState {
    fn push_char(&mut self, ch: char) {
        if self.escaped {
            self.cur.push(ch);
            self.escaped = false;
            self.active = true;
            return;
        }
        if ch == '\\' && self.quote != Some('\'') {
            self.escaped = true;
            return;
        }
        if matches!(ch, '\'' | '"') && (self.quote.is_none() || self.quote == Some(ch)) {
            self.quote = if self.quote.is_some() { None } else { Some(ch) };
            self.active = true;
            return;
        }
        if ch.is_whitespace() && self.quote.is_none() {
            if self.active {
                self.out.push(std::mem::take(&mut self.cur));
                self.active = false;
            }
            return;
        }
        self.cur.push(ch);
        self.active = true;
    }

    fn finish(mut self) -> Vec<String> {
        if self.escaped {
            self.cur.push('\\');
            self.active = true;
        }
        if self.active {
            self.out.push(self.cur);
        }
        self.out
    }
}

pub fn split_template_args(raw: &str) -> Vec<String> {
    let mut state = ArgSplitState::default();
    for ch in raw.chars() {
        state.push_char(ch);
    }
    state.finish()
}

/// Single-pass template interpolation: substituted values are never re-parsed for `$` tokens.
pub fn interpolate_template(body: &str, raw_args: &str) -> (String, Vec<String>) {
    let args = split_template_args(raw_args);
    let mut out = String::with_capacity(body.len() + raw_args.len());
    let mut i = 0usize;

    while i < body.len() {
        let rest = &body[i..];
        if !rest.starts_with('$') {
            let step = rest.find('$').unwrap_or(rest.len());
            out.push_str(&rest[..step]);
            i += step;
            continue;
        }
        if let Some((replacement, consumed)) = match_template_token(rest, raw_args, &args) {
            out.push_str(&replacement);
            i += consumed;
        } else {
            out.push('$');
            i += 1;
        }
    }
    (out, args)
}

fn match_template_token(rest: &str, raw_args: &str, args: &[String]) -> Option<(String, usize)> {
    if rest.starts_with("$ARGUMENTS") {
        return Some((raw_args.to_owned(), "$ARGUMENTS".len()));
    }
    if rest.starts_with("$@") {
        return Some((raw_args.to_owned(), 2));
    }
    if let Some(after) = rest.strip_prefix("${")
        && let Some(end) = after.find('}')
        && let Some(val) = eval_braced_expr(&after[..end], args)
    {
        return Some((val, 2 + end + 1));
    }
    let digits_len = rest[1..].bytes().take_while(u8::is_ascii_digit).count();
    if digits_len > 0
        && let Ok(idx) = rest[1..1 + digits_len].parse::<usize>()
        && idx >= 1
    {
        let val = args.get(idx - 1).cloned().unwrap_or_default();
        return Some((val, 1 + digits_len));
    }
    None
}

fn eval_braced_expr(expr: &str, args: &[String]) -> Option<String> {
    if let Some(slice_expr) = expr.strip_prefix("@:") {
        let mut parts = slice_expr.splitn(2, ':');
        let start_1 = parts.next()?.parse::<usize>().ok()?;
        let start = start_1.checked_sub(1)?;
        if start >= args.len() {
            return Some(String::new());
        }
        let end = match parts.next() {
            Some(len_str) => start.saturating_add(len_str.parse::<usize>().ok()?).min(args.len()),
            None => args.len(),
        };
        return Some(args[start..end].join(" "));
    }
    let (idx_str, default_val) = expr.split_once(":-")?;
    let idx = idx_str.parse::<usize>().ok()?.checked_sub(1)?;
    let val = args
        .get(idx)
        .filter(|s| !s.is_empty())
        .map_or(default_val, String::as_str);
    Some(val.to_owned())
}

pub fn expand_template_command(input: &str, templates: &[DiscoveredTemplate]) -> TemplateExpansion {
    let unmatched = || TemplateExpansion {
        matched: false,
        template_name: None,
        source_path: None,
        text: input.to_owned(),
        args: Vec::new(),
    };
    let Some(after_slash) = input.trim_start().strip_prefix('/') else {
        return unmatched();
    };
    let (name, raw_args) = match after_slash.find(char::is_whitespace) {
        Some(pos) => (&after_slash[..pos], after_slash[pos..].trim_start()),
        None => (after_slash, ""),
    };
    let Some(tpl) = templates.iter().find(|t| t.name == name) else {
        return unmatched();
    };
    let (text, args) = interpolate_template(&tpl.body, raw_args);
    TemplateExpansion {
        matched: true,
        template_name: Some(tpl.name.clone()),
        source_path: Some(tpl.path.to_string_lossy().into_owned()),
        text,
        args,
    }
}
