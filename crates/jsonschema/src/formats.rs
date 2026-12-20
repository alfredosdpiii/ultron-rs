//! TypeBox string formats (`date`, `time`, `date-time`, `email`, `idn-email`, `hostname`,
//! `idn-hostname`, `ipv4`, `ipv6`, `uri`, `uri-reference`, `uri-template`, `iri`,
//! `iri-reference`, `url`, `uuid`, `duration`, `json-pointer`, `json-pointer-uri-fragment`,
//! `relative-json-pointer`, `regex`) and ECMAScript `u`-flag regular expressions.

use std::sync::OnceLock;

use ultron_encoding::Url;
use ultron_regex::Regex;

use crate::unicode_tables::{
    is_arabic_like_script, is_decimal_number, is_greek_script, is_hebrew_script,
    is_japanese_script, is_letter, is_mark, is_nonspacing_mark, is_spacing_mark,
};

fn compile_ascii(pattern: &str, case_insensitive: bool) -> Regex {
    let source = if case_insensitive {
        format!("(?i){pattern}")
    } else {
        pattern.to_string()
    };
    Regex::new(&source).expect("TypeBox format pattern")
}

macro_rules! format_regex {
    ($name:ident, $pattern:expr, $insensitive:expr) => {
        fn $name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| compile_ascii($pattern, $insensitive))
        }
    };
}

const IPV4_OCTET: &str = r"(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)";
const PCHAR: &str = r"(?:[-a-z0-9._~!$&'()*+,;=:@]|%[0-9a-f]{2})";
const PCHAR_NO_COLON: &str = r"(?:[-a-z0-9._~!$&'()*+,;=@]|%[0-9a-f]{2})";

const QUERY_FRAGMENT: &str = concat!(
    r"(?:\?(?:[-a-z0-9._~!$&'()*+,;=:@/?]|%[0-9a-f]{2})*)?",
    r"(?:#(?:[-a-z0-9._~!$&'()*+,;=:@/?]|%[0-9a-f]{2})*)?",
);

fn ipv4_pattern() -> String {
    format!(r"(?:{IPV4_OCTET}\.){{3}}{IPV4_OCTET}")
}

fn ipv6_body_pattern() -> String {
    let h = "[0-9a-f]{1,4}";
    let ip4 = ipv4_pattern();
    let ls32 = format!("(?:{h}:{h}|{ip4})");
    format!(
        concat!(
            "(?:(?:(?:{h}:){{6}}|::(?:{h}:){{5}}|(?:{h})?::(?:{h}:){{4}}",
            "|(?:(?:{h}:)?{h})?::(?:{h}:){{3}}|(?:(?:{h}:){{0,2}}{h})?::(?:{h}:){{2}}",
            "|(?:(?:{h}:){{0,3}}{h})?::{h}:|(?:(?:{h}:){{0,4}}{h})?::){ls32}",
            "|(?:(?:{h}:){{0,5}}{h})?::{h}|(?:(?:{h}:){{0,6}}{h})?::)"
        ),
        h = h,
        ls32 = ls32
    )
}

fn uri_ipv6_pattern() -> String {
    format!(
        r"(?:{}|v[0-9a-f]+\.[-a-z0-9._~!$&'()*+,;=:]+)",
        ipv6_body_pattern()
    )
}

/// Authority + path or plain path after `scheme:`.
fn authority_path(colon: bool) -> String {
    let ipv4 = ipv4_pattern();
    let uri_ipv6 = uri_ipv6_pattern();
    let first = if colon { PCHAR } else { PCHAR_NO_COLON };
    let userinfo = r"(?:(?:[-a-z0-9._~!$&'()*+,;=:]|%[0-9a-f]{2})*@)?";
    let reg_name = r"(?:[-a-z0-9._~!$&'()*+,;=]|%[0-9a-f]{2})*";
    let host = format!(r"(?:\[(?:{uri_ipv6})\]|{ipv4}|{reg_name})");
    let net_path = format!(r"//{userinfo}{host}(?::\d*)?(?:/{PCHAR}*)*");
    let abs_path = format!(r"/(?:{PCHAR}+(?:/{PCHAR}*)*)?");
    let rel_path = format!(r"{first}+(?:/{PCHAR}*)*");
    format!(r"(?:{net_path}|{abs_path}|{rel_path})")
}

fn uri() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let pat = format!(r"^[a-z][a-z0-9+\-.]*:{}{QUERY_FRAGMENT}$", authority_path(true));
        compile_ascii(&pat, true)
    })
}

fn uri_reference() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let abs = authority_path(true);
        let rel = authority_path(false);
        let pat = format!(r"^(?:[a-z][a-z0-9+\-.]*:{abs}|{rel}?){QUERY_FRAGMENT}$");
        compile_ascii(&pat, true)
    })
}

const EMAIL_PATTERN: &str = concat!(
    r#"^(?:[a-z0-9!#$%&'*+/=?^_`{|}~-]+(?:\.[a-z0-9!#$%&'*+/=?^_`{|}~-]+)*"#,
    r#"|"(?:[^"\\]|\\[\x20-\x7e])*")@"#,
    r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?)*",
    r"|\[(?:IPv6:[a-f0-9:]+|(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])",
    r"(?:\.(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])){3})\])$",
);

const DURATION_PATTERN: &str = concat!(
    r"^P((\d+Y(\d+M(\d+D)?)?|\d+M(\d+D)?|\d+D)",
    r"(T(\d+H(\d+M(\d+S)?)?|\d+M(\d+S)?|\d+S))?",
    r"|T(\d+H(\d+M(\d+S)?)?|\d+M(\d+S)?|\d+S)|\d+W)$",
);

const URI_TEMPLATE_PATTERN: &str = concat!(
    r#"^(?:(?:[^\x00-\x20"<>%\\^`{|}\x7f]|%[0-9a-f]{2})"#,
    r"|\{[+#./;?&=,!@|]?(?:[a-z0-9_]|%[0-9a-f]{2})+(?:\.(?:[a-z0-9_]|%[0-9a-f]{2})+)*",
    r"(?::[1-9]\d{0,3}|\*)?(?:,(?:[a-z0-9_]|%[0-9a-f]{2})+",
    r"(?:\.(?:[a-z0-9_]|%[0-9a-f]{2})+)*(?::[1-9]\d{0,3}|\*)?)*\})*$",
);

format_regex!(email, EMAIL_PATTERN, true);
format_regex!(duration, DURATION_PATTERN, false);
format_regex!(json_pointer, r"^(?:/(?:[^~/]|~0|~1)*)*$", false);
format_regex!(
    json_pointer_fragment,
    r"^#(?:/(?:[a-z0-9_\-.!$&'()*+,;:=@]|%[0-9a-f]{2}|~0|~1)*)*$",
    true
);
format_regex!(
    relative_json_pointer,
    r"^(?:0|[1-9][0-9]*)(?:#|(?:/(?:[^~/]|~0|~1)*)*)$",
    false
);
format_regex!(uri_template, URI_TEMPLATE_PATTERN, true);
format_regex!(uuid, r"^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$", true);

fn ipv4() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile_ascii(&format!("^{}$", ipv4_pattern()), false))
}

fn ipv6() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| compile_ascii(&format!("^{}$", ipv6_body_pattern()), true))
}

fn digits(text: &str) -> Option<u32> {
    let valid = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| text.parse().unwrap_or(u32::MAX))
}

/// `IsDate`: `YYYY-MM-DD` with a real day of the month.
pub fn is_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let Some(year) = digits(&value[..4]) else {
        return false;
    };
    let Some(month) = digits(&value[5..7]) else {
        return false;
    };
    let Some(day) = digits(&value[8..]) else {
        return false;
    };
    let max_day = days_in_month(year, month);
    max_day > 0 && day >= 1 && day <= max_day
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

fn strip_fraction(rest: &str) -> Option<&str> {
    let Some(fraction) = rest.strip_prefix('.') else {
        return Some(rest);
    };
    let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
    (count > 0).then(|| &fraction[count..])
}

fn parse_hms_digits(value: &str) -> Option<(u32, u32, u32)> {
    let bytes = value.as_bytes();
    if bytes.len() < 8 || bytes[2] != b':' || bytes[5] != b':' || !value.is_char_boundary(8) {
        return None;
    }
    let hour = digits(&value[..2])?;
    let minute = digits(&value[3..5])?;
    let second = digits(&value[6..8])?;
    Some((hour, minute, second))
}

fn parse_hms(value: &str) -> Option<(u32, u32, u32, &str)> {
    let (hour, minute, second) = parse_hms_digits(value)?;
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let rest = strip_fraction(&value[8..])?;
    Some((hour, minute, second, rest))
}

fn parse_numeric_tz(negative: bool, hours: &str, mins: &str) -> Option<i64> {
    let hour = digits(hours)?;
    let minute = digits(mins)?;
    if hour > 23 || minute > 59 {
        return None;
    }
    let sign = if negative { -1 } else { 1 };
    Some(sign * i64::from(hour * 60 + minute))
}

fn parse_tz_offset_minutes(rest: &str) -> Option<i64> {
    if rest.eq_ignore_ascii_case("z") {
        return Some(0);
    }
    let bytes = rest.as_bytes();
    if bytes.len() != 6 || (bytes[0] != b'+' && bytes[0] != b'-') || bytes[3] != b':' {
        return None;
    }
    parse_numeric_tz(bytes[0] == b'-', &rest[1..3], &rest[4..6])
}

/// `IsTime` (time zone required): leap seconds only at 23:59:60 UTC.
pub fn is_time(value: &str) -> bool {
    let Some((hour, minute, second, rest)) = parse_hms(value) else {
        return false;
    };
    let Some(offset) = parse_tz_offset_minutes(rest) else {
        return false;
    };
    if second < 60 {
        return true;
    }
    let total = i64::from(hour * 60 + minute) - offset;
    total.rem_euclid(1440) == 1439
}

/// `IsDateTime`: a date and a time split at one `T` (either case).
pub fn is_date_time(value: &str) -> bool {
    let parts: Vec<&str> = value.split(['T', 't']).collect();
    parts.len() == 2 && is_date(parts[0]) && is_time(parts[1])
}

fn valid_parsed_url(parsed: &Url) -> bool {
    let Some(host) = parsed.host_str() else {
        return true;
    };
    if host.starts_with('[') {
        let inner = host.trim_start_matches('[').trim_end_matches(']');
        return ipv6().is_match(inner);
    }
    !host
        .chars()
        .any(|ch| ch <= ' ' || "<>^`{|}\\[]#/?@".contains(ch))
}

/// `URL.canParse(value)` (and with a base).
fn can_parse(value: &str, base: Option<&str>) -> bool {
    let parsed = match base {
        None => Url::parse(value),
        Some(base_url) => Url::parse(base_url).and_then(|url| url.join(value)),
    };
    parsed.is_ok_and(|url| valid_parsed_url(&url))
}

/// `%` not followed by two hex digits.
fn bad_percent(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.iter().enumerate().any(|(idx, ch)| {
        let has_hex = bytes.get(idx + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(idx + 2).is_some_and(u8::is_ascii_hexdigit);
        *ch == b'%' && !has_hex
    })
}

fn is_iri(value: &str) -> bool {
    let has_forbidden = value
        .chars()
        .any(|ch| (ch as u32) <= 0x20 || "<>^`{|}\\".contains(ch));
    if has_forbidden || bad_percent(value) {
        return false;
    }
    let narrowed = if value.encode_utf16().count() < 2048 {
        narrow_ipv_future(value)
    } else {
        value.to_string()
    };
    can_parse(&narrowed, None)
}

fn narrow_ipv_future(value: &str) -> String {
    let bytes = value.as_bytes();
    for start in 0..bytes.len() {
        if bytes[start] != b'[' || !matches!(bytes.get(start + 1), Some(b'v' | b'V')) {
            continue;
        }
        let hex = bytes[start + 2..]
            .iter()
            .take_while(|byte| byte.is_ascii_hexdigit())
            .count();
        let dot = start + 2 + hex;
        if hex == 0 || bytes.get(dot) != Some(&b'.') {
            continue;
        }
        let body = bytes[dot + 1..].iter().take_while(|byte| **byte != b']').count();
        if body == 0 || bytes.get(dot + 1 + body) != Some(&b']') {
            continue;
        }
        return format!("{}[::1]{}", &value[..start], &value[dot + 2 + body..]);
    }
    value.to_string()
}

fn is_iri_reference(value: &str) -> bool {
    let invalid = value
        .chars()
        .any(|ch| (ch as u32) <= 0x20 || ch == '\u{7f}' || ch == '\\')
        || bad_percent(value);
    let scheme_double_slash = value.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic()) && {
        let rest: String = value
            .chars()
            .skip(1)
            .skip_while(|ch| ch.is_ascii_alphanumeric() || "+-.".contains(*ch))
            .collect();
        rest.starts_with("//")
    };
    !invalid && !scheme_double_slash && can_parse(value, Some("http://example.com"))
}

/// `IsRegex`: an ECMAScript regular expression with the `u` flag.
fn is_regex(value: &str) -> bool {
    js_regex(value).is_some()
}

macro_rules! js_space_str {
    () => {
        concat!(
            r"\t\n\x0B\x0C\r \u{A0}\u{1680}\u{2000}-\u{200A}",
            r"\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}",
        )
    };
}

const JS_SPACE: &str = js_space_str!();
const JS_SPACE_CLASS: &str = concat!("[", js_space_str!(), "]");
const JS_NON_SPACE_CLASS: &str = concat!("[^", js_space_str!(), "]");

fn js_class_escape(next: char) -> Option<(&'static str, &'static str)> {
    match next {
        'd' => Some(("0-9", "[0-9]")),
        'D' => Some(("", "[^0-9]")),
        'w' => Some(("A-Za-z0-9_", "[A-Za-z0-9_]")),
        'W' => Some(("", "[^A-Za-z0-9_]")),
        's' => Some((JS_SPACE, JS_SPACE_CLASS)),
        'S' => Some(("", JS_NON_SPACE_CLASS)),
        _ => None,
    }
}

fn js_boundary_escape(next: char) -> Option<&'static str> {
    match next {
        'b' => Some(concat!(
            r"(?:(?<=[A-Za-z0-9_])(?![A-Za-z0-9_])|",
            r"(?<![A-Za-z0-9_])(?=[A-Za-z0-9_]))",
        )),
        'B' => Some(concat!(
            r"(?:(?<=[A-Za-z0-9_])(?=[A-Za-z0-9_])|",
            r"(?<![A-Za-z0-9_])(?![A-Za-z0-9_]))",
        )),
        _ => None,
    }
}

fn push_js_escape(out: &mut String, next: char, in_class: bool) {
    if !in_class && let Some(boundary) = js_boundary_escape(next) {
        out.push_str(boundary);
        return;
    }
    if let Some((inside, outside)) = js_class_escape(next) {
        if !in_class {
            out.push_str(outside);
        } else if !inside.is_empty() {
            out.push_str(inside);
        } else {
            out.push('\\');
            out.push(next);
        }
        return;
    }
    out.push('\\');
    out.push(next);
}

fn push_backslash_escape(out: &mut String, next: Option<char>, in_class: bool) {
    match next {
        Some(ch) => push_js_escape(out, ch, in_class),
        None => out.push('\\'),
    }
}

fn open_js_class(out: &mut String, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let negated = chars.next_if_eq(&'^').is_some();
    if chars.next_if_eq(&']').is_some() {
        out.push_str(if negated { r"[\s\S]" } else { "(?!)" });
        return false;
    }
    out.push('[');
    if negated {
        out.push('^');
    }
    true
}

fn step_js_regex(
    ch: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
    in_class: &mut bool,
) {
    if ch == '\\' {
        push_backslash_escape(out, chars.next(), *in_class);
    } else if ch == '[' && !*in_class {
        *in_class = open_js_class(out, chars);
    } else if ch == ']' && *in_class {
        *in_class = false;
        out.push(ch);
    } else if ch == '.' && !*in_class {
        out.push_str(r"[^\n\r\u{2028}\u{2029}]");
    } else {
        out.push(ch);
    }
}

/// `pattern`'s regular expression: `new RegExp(pattern, "u")`, translated to `ultron_regex`.
pub fn js_regex(pattern: &str) -> Option<Regex> {
    let mut out = String::new();
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        step_js_regex(ch, &mut chars, &mut out, &mut in_class);
    }
    if quantifier_out_of_order(pattern) {
        return None;
    }
    Regex::new(&out).ok()
}

/// `{m,n}` with `m > n`, a syntax error in ECMAScript.
fn quantifier_out_of_order(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\\' {
            idx += 2;
            continue;
        }
        if bytes[idx] == b'{' && has_reversed_bounds(&pattern[idx + 1..]) {
            return true;
        }
        idx += 1;
    }
    false
}

fn has_reversed_bounds(rest: &str) -> bool {
    let Some(end) = rest.find('}') else {
        return false;
    };
    let Some((low, high)) = rest[..end].split_once(',') else {
        return false;
    };
    let (Ok(low), Ok(high)) = (low.parse::<u64>(), high.parse::<u64>()) else {
        return false;
    };
    low > high
}

/// `IsHostname`: ASCII or punycode labels of 1-63 characters, at most 253 total, no trailing dot.
pub fn is_hostname(value: &str) -> bool {
    let len = value.encode_utf16().count();
    if len == 0 || len > 253 || value.ends_with('.') {
        return false;
    }
    value.split('.').all(|label| {
        let label_len = label.encode_utf16().count();
        (1..=63).contains(&label_len) && (is_puny_label(label) || is_ascii_label(label))
    })
}

fn is_ascii_label(label: &str) -> bool {
    !label.starts_with('-')
        && !label.ends_with('-')
        && !(label.chars().nth(2) == Some('-') && label.chars().nth(3) == Some('-'))
        && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn is_ace_prefixed(label: &str) -> bool {
    label.to_lowercase().starts_with("xn--")
}

fn is_puny_label(label: &str) -> bool {
    if !is_ace_prefixed(label) {
        return false;
    }
    let body: String = label.chars().skip(4).collect::<String>().to_lowercase();
    if body.rfind('-') == Some(0) {
        return false;
    }
    match puny_decode(&body) {
        Some(decoded) if !decoded.is_ascii() => is_unicode_label(&decoded),
        _ => false,
    }
}

const BASE: u32 = 36;
const TMIN: u32 = 1;
const TMAX: u32 = 26;

fn adapt(delta: u32, points: u32, first: bool) -> u32 {
    let mut delta = if first { delta / 700 } else { delta >> 1 };
    delta += delta / points;
    let mut k = 0;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + ((BASE - TMIN + 1) * delta) / (delta + 38)
}

fn decode_basic_prefix(units: &[u16]) -> Option<(Vec<u32>, usize)> {
    let Some(delim) = units.iter().rposition(|unit| *unit == b'-' as u16) else {
        return Some((Vec::new(), 0));
    };
    let mut output = Vec::with_capacity(delim);
    for &unit in &units[..delim] {
        if unit >= 0x80 {
            return None;
        }
        output.push(u32::from(unit));
    }
    Some((output, delim + 1))
}

fn puny_digit(ch: u16) -> Option<u32> {
    match ch {
        0x61..=0x7a => Some(u32::from(ch) - 0x61),
        0x30..=0x39 => Some(u32::from(ch) - 0x30 + 26),
        _ => None,
    }
}

fn puny_threshold(k: u32, bias: u32) -> u32 {
    k.saturating_sub(bias).clamp(TMIN, TMAX)
}

fn decode_delta(units: &[u16], index: &mut usize, i: &mut u32, bias: u32) -> Option<()> {
    let (mut weight, mut k) = (1u32, BASE);
    loop {
        let ch = *units.get(*index)?;
        *index += 1;
        let digit = puny_digit(ch)?;
        *i = i.checked_add(digit.checked_mul(weight)?)?;
        let threshold = puny_threshold(k, bias);
        if digit < threshold {
            return Some(());
        }
        weight = weight.checked_mul(BASE - threshold)?;
        k += BASE;
    }
}

/// `Decode` of TypeBox's punycode (lowercase digits only).
fn puny_decode(value: &str) -> Option<String> {
    let units: Vec<u16> = value.encode_utf16().collect();
    let (mut output, mut index) = decode_basic_prefix(&units)?;
    let (mut code_point, mut i, mut bias) = (128u32, 0u32, 72u32);
    while index < units.len() {
        let old = i;
        decode_delta(&units, &mut index, &mut i, bias)?;
        let len = output.len() as u32 + 1;
        bias = adapt(i - old, len, old == 0);
        code_point = code_point.checked_add(i / len)?;
        i %= len;
        output.insert(i as usize, code_point);
        i += 1;
    }
    output.into_iter().map(char::from_u32).collect()
}

fn puny_encode_digit(digit: u32) -> char {
    let code = if digit < 26 { digit + 0x61 } else { digit - 26 + 0x30 };
    char::from_u32(code).unwrap_or('a')
}

fn append_encoded_delta(result: &mut String, mut quotient: u32, bias: u32) {
    let mut k = BASE;
    loop {
        let threshold = puny_threshold(k, bias);
        if quotient < threshold {
            break;
        }
        let digit = threshold + (quotient - threshold) % (BASE - threshold);
        result.push(puny_encode_digit(digit));
        quotient = (quotient - threshold) / (BASE - threshold);
        k += BASE;
    }
    result.push(puny_encode_digit(quotient));
}

/// `Encode` of TypeBox's punycode (its length bounds a Unicode label).
fn puny_encode(input: &str) -> String {
    let basic: String = input.chars().filter(char::is_ascii).collect();
    let mut result = basic.clone();
    if !basic.is_empty() {
        result.push('-');
    }

    let points: Vec<u32> = input.chars().map(u32::from).collect();
    let basic_len = basic.chars().count() as u32;
    let (mut code_point, mut delta, mut bias) = (128u32, 0u32, 72u32);
    let mut handled = basic_len;

    while (handled as usize) < points.len() {
        let next_min = points
            .iter()
            .copied()
            .filter(|point| *point >= code_point)
            .min()
            .unwrap_or(code_point);
        delta = delta.saturating_add((next_min - code_point).saturating_mul(handled + 1));
        code_point = next_min;

        for &point in &points {
            if point < code_point {
                delta = delta.saturating_add(1);
                continue;
            }
            if point != code_point {
                continue;
            }
            append_encoded_delta(&mut result, delta, bias);
            bias = adapt(delta, handled + 1, handled == basic_len);
            delta = 0;
            handled += 1;
        }
        delta = delta.saturating_add(1);
        code_point += 1;
    }
    result
}

/// `GetBidiClass`.
fn bidi_class(ch: char) -> &'static str {
    if ch.is_ascii_digit() || ('\u{06f0}'..='\u{06f9}').contains(&ch) {
        "EN"
    } else if ('\u{0660}'..='\u{0669}').contains(&ch) {
        "AN"
    } else if is_nonspacing_mark(ch) {
        "NSM"
    } else if is_hebrew_script(ch) {
        "R"
    } else if is_arabic_like_script(ch) {
        "AL"
    } else if is_letter(ch) {
        "L"
    } else {
        "ON"
    }
}

fn has_rtl(value: &str) -> bool {
    value
        .chars()
        .any(|ch| matches!(bidi_class(ch), "R" | "AL" | "AN"))
}

fn has_bidi_chars(label: &str) -> bool {
    if is_ace_prefixed(label) {
        let body: String = label.chars().skip(4).collect::<String>().to_lowercase();
        return puny_decode(&body).is_some_and(|decoded| has_rtl(&decoded));
    }
    has_rtl(label)
}

fn satisfies_bidi_rule(value: &str) -> bool {
    let mut rtl = false;
    let (mut saw_en, mut saw_an) = (false, false);

    for (index, ch) in value.chars().enumerate() {
        let class = bidi_class(ch);
        if index == 0 {
            if !matches!(class, "L" | "R" | "AL") {
                return false;
            }
            rtl = matches!(class, "R" | "AL");
        }
        let allowed: &[&str] = if rtl {
            &["R", "AL", "AN", "EN", "ES", "CS", "ET", "ON", "BN", "NSM"]
        } else {
            &["L", "EN", "ES", "CS", "ET", "ON", "BN", "NSM"]
        };
        if !allowed.contains(&class) {
            return false;
        }
        saw_en |= class == "EN";
        saw_an |= class == "AN";
    }
    !(rtl && saw_en && saw_an)
}

const VIRAMA: &[u32] = &[
    0x094d, 0x09cd, 0x0a4d, 0x0acd, 0x0b4d, 0x0bcd, 0x0c4d, 0x0ccd, 0x0d3b, 0x0d3c, 0x0d4d,
    0x0dca, 0x1b44, 0x1baa, 0x1bab, 0xa9c0, 0x11046, 0x1107f, 0x110b9, 0x11133, 0x11134, 0x111c0,
    0x11235, 0x1134d, 0x11442, 0x114c2, 0x115bf, 0x1163f, 0x116b6, 0x11c3f, 0x11d44, 0x11d45,
];

fn has_valid_label_length_and_bidi(value: &str) -> bool {
    if !value.is_ascii() && puny_encode(value).encode_utf16().count() + 4 > 63 {
        return false;
    }
    !has_rtl(value) || satisfies_bidi_rule(value)
}

fn has_valid_label_edges(chars: &[char]) -> bool {
    if chars.first() == Some(&'-')
        || chars.last() == Some(&'-')
        || chars.get(2..4) == Some(&['-', '-'])
    {
        return false;
    }
    !chars.first().is_some_and(|ch| is_mark(*ch))
}

fn is_permitted_label_char(ch: char) -> bool {
    const DISALLOWED: &str =
        "\u{0640}\u{07fa}\u{302e}\u{302f}\u{3031}\u{3032}\u{3033}\u{3034}\u{3035}\u{303b}";
    if DISALLOWED.contains(ch) {
        return false;
    }
    const EXTRA: &str = concat!(
        "-+.,:/\u{00b7}\u{0375}\u{05f3}\u{05f4}\u{200c}\u{200d}",
        "\u{30fb}\u{00df}\u{03c2}\u{06fd}\u{06fe}\u{0f0b}\u{3007}",
    );
    is_letter(ch)
        || is_decimal_number(ch)
        || is_nonspacing_mark(ch)
        || is_spacing_mark(ch)
        || EXTRA.contains(ch)
}

fn is_zwnj_prev(prev: char) -> bool {
    (prev as u32) >= 0x80 || VIRAMA.contains(&(prev as u32))
}

fn context_ok(ch: char, prev: Option<char>, next: Option<char>) -> bool {
    match ch {
        '\u{00b7}' => prev == Some('l') && next == Some('l'),
        '\u{0375}' => next.is_some_and(is_greek_script),
        '\u{05f3}' | '\u{05f4}' => prev.is_some_and(is_hebrew_script),
        '\u{200c}' => prev.is_some_and(is_zwnj_prev),
        '\u{200d}' => prev.is_some_and(|p| VIRAMA.contains(&(p as u32))),
        _ => true,
    }
}

/// `IsUnicodeLabel` (RFC 5891/5892 rules as TypeBox applies them).
fn is_unicode_label(value: &str) -> bool {
    if !has_valid_label_length_and_bidi(value) {
        return false;
    }
    let chars: Vec<char> = value.chars().collect();
    if !has_valid_label_edges(&chars) {
        return false;
    }
    let mut has_japanese = false;
    for (idx, &ch) in chars.iter().enumerate() {
        let prev = idx.checked_sub(1).map(|p| chars[p]);
        let next = chars.get(idx + 1).copied();
        if !is_permitted_label_char(ch) || !context_ok(ch, prev, next) {
            return false;
        }
        has_japanese |= is_japanese_script(ch);
    }
    !(value.contains('\u{30fb}') && !has_japanese)
}

fn nfc(value: &str) -> String {
    ultron_unicode::to_nfc(value)
}

fn is_ignorable_idn_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{180b}'..='\u{180d}'
            | '\u{200b}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}

pub fn is_idn_hostname(value: &str) -> bool {
    if value.is_empty() || value.contains(' ') {
        return false;
    }
    let widened: String = value
        .chars()
        .map(|ch| match ch {
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
            _ => ch,
        })
        .collect();
    let normalized: String = nfc(&widened)
        .chars()
        .filter(|ch| !is_ignorable_idn_char(*ch))
        .map(|ch| if matches!(ch, '\u{3002}' | '\u{ff0e}' | '\u{ff61}') { '.' } else { ch })
        .collect();
    if normalized.encode_utf16().count() > 253 {
        return false;
    }

    let labels: Vec<&str> = normalized.split('.').collect();
    let bidi = labels.iter().any(|label| has_bidi_chars(label));
    labels.iter().all(|label| {
        let len = label.encode_utf16().count();
        (1..=63).contains(&len)
            && (is_puny_label(label) || is_unicode_label(label))
            && (!bidi || satisfies_bidi_rule(label))
    })
}

const IDN_EMAIL_PATTERN: &str = concat!(
    r#"(?i)^(?:[A-Za-z0-9!#$%&'*+/=?^_`{|}~\u{0080}-\u{10FFFF}-]+"#,
    r"(?:\.[A-Za-z0-9!#$%&'*+/=?^_`{|}~\u{0080}-\u{10FFFF}-]+)*",
    r#"|"(?:[^"\\]|\\.)*")@"#,
    r"[\p{L}\p{N}](?:[\p{L}\p{N}-]{0,62})(?<!-)",
    r"(?:\.[\p{L}\p{N}](?:[\p{L}\p{N}-]{0,62})(?<!-))*$",
);

fn is_idn_email(value: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(IDN_EMAIL_PATTERN).expect("idn-email pattern"))
        .is_match(&nfc(value))
}

type RegexFormat = (&'static str, fn() -> &'static Regex);
type StrFormat = (&'static str, fn(&str) -> bool);

const REGEX_FORMATS: &[RegexFormat] = &[
    ("duration", duration),
    ("email", email),
    ("ipv4", ipv4),
    ("ipv6", ipv6),
    ("json-pointer-uri-fragment", json_pointer_fragment),
    ("json-pointer", json_pointer),
    ("relative-json-pointer", relative_json_pointer),
    ("uri-reference", uri_reference),
    ("uri-template", uri_template),
    ("uri", uri),
    ("uuid", uuid),
];

fn is_url(value: &str) -> bool {
    can_parse(value, None)
}

const STR_FORMATS: &[StrFormat] = &[
    ("date-time", is_date_time),
    ("date", is_date),
    ("hostname", is_hostname),
    ("idn-email", is_idn_email),
    ("idn-hostname", is_idn_hostname),
    ("iri-reference", is_iri_reference),
    ("iri", is_iri),
    ("regex", is_regex),
    ("time", is_time),
    ("url", is_url),
];

/// Whether `value` matches TypeBox format `format` (an unknown format matches).
pub fn matches(format: &str, value: &str) -> bool {
    if let Some((_, re)) = REGEX_FORMATS.iter().find(|(name, _)| *name == format) {
        return re().is_match(value);
    }
    if let Some((_, check)) = STR_FORMATS.iter().find(|(name, _)| *name == format) {
        return check(value);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_time_leap_seconds() {
        assert!(is_time("23:59:60Z"));
        assert!(is_time("23:59:60z"));
        assert!(is_time("00:59:60+01:00"));
        assert!(is_time("18:59:60-05:00"));
        assert!(is_time("12:00:00-00:00"));
        assert!(!is_time("23:59:60+01:00"));
        assert!(!is_time("03:04:05.Z"));
        assert!(!is_time("00:00:00+00:\u{e9}"));
    }

    #[test]
    fn test_js_regex_classes() {
        let empty = js_regex("[]");
        assert!(empty.is_some());
        assert!(!empty.is_some_and(|re| re.is_match("a")));

        let any_char = js_regex("[^]");
        assert!(any_char.is_some_and(|re| re.is_match("\n")));

        let in_class = js_regex(r"[\D]");
        assert!(in_class.is_some_and(|re| re.is_match("a")));
        assert!(!js_regex(r"[\D]").is_some_and(|re| re.is_match("5")));

        let boundary = js_regex(r"\bfoo\b");
        assert!(boundary.is_some_and(|re| re.is_match("foo bar")));
        let non_boundary = js_regex(r"\Bfoo\B");
        assert!(non_boundary.is_some_and(|re| re.is_match("afoob")));

        assert!(js_regex(r"\").is_none());
        assert!(js_regex("[").is_none());
        assert!(js_regex("a{2,1}").is_none());
        assert!(js_regex(r"\{2,1\}").is_some());
    }

    #[test]
    fn test_puny_decode_edges() {
        assert_eq!(puny_decode("mnchen-3ya").as_deref(), Some("m\u{fc}nchen"));
        assert_eq!(puny_decode("99999999999999"), None);
        assert_eq!(puny_decode("\u{e9}-abc"), None);
        assert_eq!(puny_decode("MNCHEN-3YA"), None);
        assert_eq!(puny_decode("0b"), None);
    }

    #[test]
    fn test_unicode_label_context() {
        assert!(is_unicode_label("l\u{00b7}l"));
        assert!(!is_unicode_label("a\u{00b7}b"));
        assert!(is_unicode_label("\u{0375}\u{03b1}"));
        assert!(!is_unicode_label("\u{0375}a"));
        assert!(is_unicode_label("\u{05d0}\u{05f3}"));
        assert!(!is_unicode_label("a\u{05f3}"));
        assert!(is_unicode_label("\u{0627}\u{200c}\u{0628}"));
        assert!(!is_unicode_label("a\u{200c}b"));
        assert!(is_unicode_label("\u{0915}\u{094d}\u{200d}"));
        assert!(!is_unicode_label("a\u{200d}b"));
        assert!(is_unicode_label("\u{30ab}\u{30fb}\u{30bf}"));
        assert!(!is_unicode_label("abc\u{30fb}def"));
        assert!(!is_unicode_label("\u{0301}abc"));
        let too_long: String = "\u{00fc}".repeat(60);
        assert!(!is_unicode_label(&too_long));
    }

    #[test]
    fn matches_all_registered_formats() {
        let valid = [
            ("custom-unknown", "anything"),
            ("url", "https://example.com/a"),
            ("email", "alice@example.com"),
            ("idn-email", "m\u{fc}ller@m\u{fc}nchen.de"),
            ("idn-hostname", "m\u{fc}nchen.de"),
            ("ipv4", "192.168.0.1"),
            ("ipv6", "2001:db8::1"),
            ("uuid", "550e8400-e29b-41d4-a716-446655440000"),
            ("duration", "P1Y2M3DT4H5M6S"),
            ("json-pointer", "/a/b~0c/d~1e"),
            ("relative-json-pointer", "1/a/b"),
            ("uri", "https://example.com/path?q=1#top"),
            ("uri-reference", "/relative/path?q=1"),
            ("uri-template", "https://example.com/{id}"),
            ("iri", "https://example.com/caf\u{e9}"),
            ("iri-reference", "/caf\u{e9}"),
            ("regex", "^[a-z]+$"),
        ];
        for (format, sample) in valid {
            assert!(matches(format, sample), "expected {format} to match {sample}");
        }

        let invalid = [
            ("url", "not a url"),
            ("email", "not-an-email"),
            ("ipv4", "999.0.0.1"),
            ("regex", "["),
        ];
        for (format, sample) in invalid {
            assert!(!matches(format, sample), "expected {format} to reject {sample}");
        }
    }
}
