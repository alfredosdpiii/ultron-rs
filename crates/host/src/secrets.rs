//! Secret masking of cell output, ported from ultron/secrets.ts (`SecretDetector` over
//! `rlm/secret-patterns.json`), ultron/rlm/output-secrets.ts (`ULTRON_MASK_SECRETS`), and
//! ultron/sensitive.ts.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use ultron_json::JsonValue;
use ultron_regex::Regex;

const PATTERNS: &str = ultron_assets::SECRET_PATTERNS;
const KNOWN_SECRET_MIN_LENGTH: usize = 8;
/// JavaScript's ASCII word character, for `\b` and `\B`.
const WORD_CHAR: &str = "[A-Za-z0-9_]";
/// JavaScript's `\s` (WhiteSpace and LineTerminator), without the class brackets.
const JS_SPACE: &str =
    r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

fn push_js_flags(flags: &str, out: &mut String) -> Result<(), String> {
    for flag in flags.chars() {
        match flag {
            'i' | 'm' => out.push_str(&format!("(?{flag})")),
            _ => return Err(format!("secret pattern flag {flag} is not portable")),
        }
    }
    Ok(())
}

fn js_escape_replacement(next: char, in_class: bool) -> Option<String> {
    const STATIC: &[(char, bool, &str)] = &[
        ('d', false, "[0-9]"),
        ('d', true, "0-9"),
        ('D', false, "[^0-9]"),
        ('w', false, "[A-Za-z0-9_]"),
        ('w', true, "A-Za-z0-9_"),
        ('W', false, "[^A-Za-z0-9_]"),
    ];
    if let Some(&(_, _, replacement)) = STATIC
        .iter()
        .find(|&&(ch, cls, _)| ch == next && cls == in_class)
    {
        return Some(replacement.to_owned());
    }
    if in_class {
        return None;
    }
    match next {
        'b' => Some(format!("(?:(?<={WORD_CHAR})(?!{WORD_CHAR})|(?<!{WORD_CHAR})(?={WORD_CHAR}))")),
        'B' => Some(format!("(?:(?<={WORD_CHAR})(?={WORD_CHAR})|(?<!{WORD_CHAR})(?!{WORD_CHAR}))")),
        's' => Some(format!("[{JS_SPACE}]")),
        'S' => Some(format!("[^{JS_SPACE}]")),
        _ => None,
    }
}

fn push_js_escaped(chars: &mut std::str::Chars<'_>, in_class: bool, out: &mut String) {
    let Some(next) = chars.next() else {
        out.push('\\');
        return;
    };
    match js_escape_replacement(next, in_class) {
        Some(replacement) => out.push_str(&replacement),
        None => {
            out.push('\\');
            out.push(next);
        }
    }
}

/// Compile a JavaScript pattern (flags `i`, `m` only) with JavaScript's ASCII `\b`, `\d`, `\w` and its `\s`.
pub fn js_regex(pattern: &str, flags: &str) -> Result<Regex, String> {
    let mut out = String::new();
    push_js_flags(flags, &mut out)?;
    let mut chars = pattern.chars();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => push_js_escaped(&mut chars, in_class, &mut out),
            '[' if !in_class => {
                in_class = true;
                out.push(ch);
            }
            ']' if in_class => {
                in_class = false;
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    Regex::new(&out).map_err(|error| format!("{pattern}: {error}"))
}

/// A finding: the rule id and the byte offsets of the value in the scanned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretFinding {
    pub kind: String,
    pub start: usize,
    pub end: usize,
    pub preview: String,
}

struct Rule {
    id: String,
    regex: Regex,
    group: usize,
    mask: bool,
    scan: bool,
    keywords: Vec<String>,
    caseless: bool,
    min_entropy: f64,
    letter_and_digit: bool,
    reject: Option<Regex>,
    allow: Option<Regex>,
}

pub struct SecretDetector {
    rules: Vec<Rule>,
    safe: Vec<Regex>,
    test_value: Regex,
}

/// Bits of Shannon entropy per character (code points counted, divided by the UTF-16 length as JS does).
pub fn shannon_entropy(value: &str) -> f64 {
    if value.is_empty() {
        return 0.0;
    }
    let mut counts: Vec<(char, usize)> = Vec::new();
    for ch in value.chars() {
        match counts.iter_mut().find(|(seen, _)| *seen == ch) {
            Some((_, count)) => *count += 1,
            None => counts.push((ch, 1)),
        }
    }
    let length = jsrt::utf16::len(value) as f64;
    counts.iter().fold(0.0, |bits, (_, count)| {
        let prob = *count as f64 / length;
        bits - prob * prob.log2()
    })
}

/// A redacted preview: up to 4 leading UTF-16 units (a quarter of the value at most) and the length.
pub fn preview_secret(value: &str) -> String {
    let units: Vec<u16> = value.encode_utf16().collect();
    let keep = 4.min(units.len() / 4);
    format!("{}…({} chars)", String::from_utf16_lossy(&units[..keep]), units.len())
}

fn string_field<'a>(value: &'a JsonValue, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JsonValue::as_str)
}

fn dedupe_findings(mut found: Vec<(SecretFinding, usize)>) -> Vec<SecretFinding> {
    found.sort_by(|(left, left_order), (right, right_order)| {
        left.start
            .cmp(&right.start)
            .then((right.end - right.start).cmp(&(left.end - left.start)))
            .then(left_order.cmp(right_order))
    });
    let mut kept: Vec<SecretFinding> = Vec::new();
    for (finding, _) in found {
        if kept.last().is_some_and(|last| finding.start < last.end) {
            continue;
        }
        kept.push(finding);
    }
    kept
}

fn parse_rule(rule: &JsonValue) -> Result<Rule, String> {
    let flags = string_field(rule, "flags").unwrap_or_default();
    let caseless = flags.contains('i');
    let scopes: Vec<String> = rule.get("scopes").and_then(JsonValue::as_array).map_or_else(
        || vec!["mask".into(), "scan".into()],
        |scopes| {
            scopes
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        },
    );
    let optional = |key: &str, flags_key: &str| -> Result<Option<Regex>, String> {
        string_field(rule, key)
            .map(|pattern| js_regex(pattern, string_field(rule, flags_key).unwrap_or_default()))
            .transpose()
    };
    let keywords = rule
        .get("keywords")
        .and_then(JsonValue::as_array)
        .map_or_else(Vec::new, |words| {
            words
                .iter()
                .filter_map(JsonValue::as_str)
                .map(|word| if caseless { word.to_lowercase() } else { word.to_owned() })
                .collect()
        });

    Ok(Rule {
        id: string_field(rule, "id").unwrap_or_default().to_owned(),
        regex: js_regex(string_field(rule, "regex").unwrap_or_default(), flags)?,
        group: rule.get("group").and_then(JsonValue::as_u64).unwrap_or(0) as usize,
        mask: scopes.iter().any(|scope| scope == "mask"),
        scan: scopes.iter().any(|scope| scope == "scan"),
        keywords,
        caseless,
        min_entropy: rule
            .get("minEntropy")
            .and_then(JsonValue::as_f64)
            .unwrap_or(0.0),
        letter_and_digit: rule.get("requireLetterAndDigit") == Some(&JsonValue::Bool(true)),
        reject: optional("rejectValue", "rejectValueFlags")?,
        allow: optional("allowValue", "allowValueFlags")?,
    })
}

impl SecretDetector {
    /// The detector for a `secret-patterns.json` document.
    pub fn new(data: &JsonValue) -> Result<Self, String> {
        let empty = Vec::new();
        let list = |key: &str| data.get(key).and_then(JsonValue::as_array).unwrap_or(&empty);
        let mut rules = Vec::new();
        for rule in list("rules") {
            rules.push(parse_rule(rule)?);
        }
        let safe = list("safeSpans")
            .iter()
            .map(|span| js_regex(string_field(span, "regex").unwrap_or_default(), ""))
            .collect::<Result<_, _>>()?;
        let test = data.get("testValue").cloned().unwrap_or(JsonValue::Null);
        let test_value = js_regex(
            string_field(&test, "regex").unwrap_or_default(),
            string_field(&test, "flags").unwrap_or_default(),
        )?;
        Ok(SecretDetector {
            rules,
            safe,
            test_value,
        })
    }

    /// The detector for the shipped rules (`rlm/secret-patterns.json`), built once.
    pub fn shipped() -> &'static SecretDetector {
        static DETECTOR: OnceLock<SecretDetector> = OnceLock::new();
        DETECTOR.get_or_init(|| {
            let data = ultron_json::parse(PATTERNS).expect("secret-patterns.json is JSON");
            SecretDetector::new(&data).expect("secret-patterns.json compiles")
        })
    }

    /// Rule ids, in priority order.
    pub fn kinds(&self) -> Vec<&str> {
        self.rules.iter().map(|rule| rule.id.as_str()).collect()
    }

    /// Non-overlapping findings in `text`, in order; `mask` selects the masking scope, else the scan scope.
    pub fn scan(&self, text: &str, mask: bool) -> Vec<SecretFinding> {
        if text.is_empty() {
            return Vec::new();
        }
        let lower = OnceLock::new();
        let safe = OnceLock::new();
        let mut found: Vec<(SecretFinding, usize)> = Vec::new();
        for (order, rule) in self.rules.iter().enumerate() {
            if self.rule_applies(rule, mask, text, &lower) {
                self.collect_rule_findings(rule, order, text, &safe, &mut found);
            }
        }
        dedupe_findings(found)
    }

    fn rule_applies(&self, rule: &Rule, mask: bool, text: &str, lower: &OnceLock<String>) -> bool {
        let in_scope = if mask { rule.mask } else { rule.scan };
        if !in_scope {
            return false;
        }
        if rule.keywords.is_empty() {
            return true;
        }
        let haystack = if rule.caseless {
            lower.get_or_init(|| text.to_lowercase()).as_str()
        } else {
            text
        };
        rule.keywords.iter().any(|word| haystack.contains(word.as_str()))
    }

    fn collect_rule_findings(
        &self,
        rule: &Rule,
        order: usize,
        text: &str,
        safe: &OnceLock<Vec<(usize, usize)>>,
        found: &mut Vec<(SecretFinding, usize)>,
    ) {
        for captures in rule.regex.captures_iter(text) {
            let Some(span) = captures.get(rule.group) else {
                continue;
            };
            let (start, end) = (span.start(), span.end());
            let value = span.as_str();
            if !self.plausible(rule, value) {
                continue;
            }
            let safe_spans = safe.get_or_init(|| self.safe_spans(text));
            if safe_spans.iter().any(|&(from, to)| from <= start && end <= to) {
                continue;
            }
            let finding = SecretFinding {
                kind: rule.id.clone(),
                start,
                end,
                preview: preview_secret(value),
            };
            found.push((finding, order));
        }
    }

    /// `text` with every masking finding replaced by `[REDACTED:<kind>]`, and how many were replaced.
    pub fn redact_counted(&self, text: &str) -> (String, usize) {
        let findings = self.scan(text, true);
        let mut out = String::new();
        let mut cursor = 0;
        for finding in &findings {
            out.push_str(&text[cursor..finding.start]);
            out.push_str(&format!("[REDACTED:{}]", finding.kind));
            cursor = finding.end;
        }
        out.push_str(&text[cursor..]);
        (out, findings.len())
    }

    fn plausible(&self, rule: &Rule, value: &str) -> bool {
        let matches = |regex: &Regex| regex.is_match(value);
        if value.is_empty() {
            return false;
        }
        if rule.letter_and_digit
            && !(value.bytes().any(|byte| byte.is_ascii_alphabetic())
                && value.bytes().any(|byte| byte.is_ascii_digit()))
        {
            return false;
        }
        if rule.min_entropy > 0.0 && shannon_entropy(value) < rule.min_entropy {
            return false;
        }
        if rule.reject.as_ref().is_some_and(matches) || rule.allow.as_ref().is_some_and(matches) {
            return false;
        }
        !matches(&self.test_value)
    }

    fn safe_spans(&self, text: &str) -> Vec<(usize, usize)> {
        self.safe
            .iter()
            .flat_map(|regex| regex.find_iter(text))
            .map(|found| (found.start(), found.end()))
            .collect()
    }
}

/// Whether cell output is masked: `ULTRON_MASK_SECRETS` set to off, 0, false or no turns it off.
pub fn mask_secrets_enabled(value: Option<&str>) -> bool {
    let value = value.map_or_else(String::new, |raw| raw.trim().to_lowercase());
    value.is_empty() || !["off", "0", "false", "no"].contains(&value.as_str())
}

/// Cell output masking: values known to be secret (MCP env values, headers, OAuth tokens) and the shipped rules.
#[derive(Default)]
pub struct OutputMasker {
    known: Mutex<Vec<String>>,
}

impl OutputMasker {
    /// Mask these exact values from now on; values shorter than 8 characters after trimming are skipped.
    pub fn register_secret_values(&self, values: &[JsonValue]) {
        let mut known = jsrt::sync::lock(&self.known);
        for value in values.iter().filter_map(JsonValue::as_str) {
            let trimmed = value.trim();
            if jsrt::utf16::len(trimmed) >= KNOWN_SECRET_MIN_LENGTH
                && !known.iter().any(|existing| existing == trimmed)
            {
                known.push(trimmed.to_owned());
            }
        }
    }

    /// `text` with secrets masked and how many were, unless `mask_secrets` (`ULTRON_MASK_SECRETS`) turns masking off.
    pub fn mask_counted(&self, text: &str, mask_secrets: Option<&str>) -> (String, usize) {
        if text.is_empty() || !mask_secrets_enabled(mask_secrets) {
            return (text.to_owned(), 0);
        }
        let mut out = text.to_owned();
        let mut masked = 0;
        for secret in jsrt::sync::lock(&self.known).iter() {
            masked += out.matches(secret.as_str()).count();
            out = out.replace(secret.as_str(), "[REDACTED:known_secret]");
        }
        let (out, detected) = SecretDetector::shipped().redact_counted(&out);
        (out, masked + detected)
    }
}

fn any_match(patterns: &[(&str, &str)], text: &str) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    patterns.iter().any(|(pattern, flags)| {
        cache
            .entry(format!("{flags}/{pattern}"))
            .or_insert_with(|| js_regex(pattern, flags).expect("sensitive pattern compiles"))
            .is_match(text)
    }) || !SecretDetector::shipped().scan(text, true).is_empty()
}

const SENSITIVE_MEMORY_PATTERNS: &[(&str, &str)] = &[
    (r"\b(?:sk|ghp|github_pat|xox[baprs]|AIza|AKIA)[A-Za-z0-9_-]{8,}\b", "i"),
    (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", "i"),
    (
        concat!(
            r"\b(?:api[_ -]?key|access[_ -]?token|auth[_ -]?token",
            r"|password|passwd|secret|private[_ -]?key)\s*[:=]\s*\S+"
        ),
        "i",
    ),
    (r"\bbearer\s+[A-Za-z0-9._~+/=-]{16,}\b", "i"),
    (r"\b\d{3}-\d{2}-\d{4}\b", ""),
];

const CODE_SECRET_PATTERNS: &[(&str, &str)] = &[
    (
        concat!(
            r"\b(?:sk-(?:proj-|live-|test-)?|sk_live_|sk_test_|ghp_|gho_",
            r"|github_pat_|xox[baprs]-|AIza|AKIA|ASIA)[A-Za-z0-9_-]{12,}"
        ),
        "",
    ),
    (r"-----BEGIN [A-Z ]*PRIVATE KEY-----", ""),
    (
        concat!(
            r"\b(?:api[_-]?key|access[_-]?token|auth[_-]?token",
            r"|password|passwd|secret|private[_-]?key)\s*[:=]\s*[\x22'][^\x22'\s]{8,}[\x22']"
        ),
        "i",
    ),
    (r"\bbearer\s+[A-Za-z0-9._~+/=-]{20,}", "i"),
    (r"\b\d{3}-\d{2}-\d{4}\b", ""),
];

/// Whether memory text holds a secret or personal identifier (`sensitive.ts containsSensitiveMemory`).
pub fn contains_sensitive_memory(text: &str) -> bool {
    any_match(SENSITIVE_MEMORY_PATTERNS, text)
}

/// Whether a code skill proposal holds a secret (`sensitive.ts containsCodeSecret`).
pub fn contains_code_secret(text: &str) -> bool {
    any_match(CODE_SECRET_PATTERNS, text)
}
