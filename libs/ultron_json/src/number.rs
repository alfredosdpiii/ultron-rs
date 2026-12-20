//! JavaScript number semantics: `Number.prototype.toString`, `toFixed`, `Math.round`,
//! safe integers, and `Number(text)` parsing.

use crate::value::{JsonNumber, JsonValue};

/// `Number.MAX_SAFE_INTEGER` (2^53 - 1).
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const SAFE_DOUBLE_BOUND: f64 = 9_007_199_254_740_992.0;

/// Returns true when `value` is finite, integral, and within ±(2^53 - 1).
pub fn is_safe_integer(value: f64) -> bool {
    value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER as f64
}

/// Extracts an `i64` only when `Number.isSafeInteger(value)` holds in JavaScript.
pub fn safe_integer(value: &JsonValue) -> Option<i64> {
    let number = value.as_number()?;
    if let Some(int_val) = number.as_i64() {
        return (int_val.unsigned_abs() <= MAX_SAFE_INTEGER as u64).then_some(int_val);
    }
    if number.is_u64() {
        return None;
    }
    let float_val = number.as_f64()?;
    is_safe_integer(float_val).then_some(float_val as i64)
}

/// Converts a JS double to a [`JsonValue`]: integral values within ±2^53 become integers,
/// other finite values stay floats, and `NaN` / infinities become `null`.
pub fn js_number(value: f64) -> JsonValue {
    if value.fract() == 0.0 && value.abs() < SAFE_DOUBLE_BOUND {
        JsonValue::Number(JsonNumber::from_i64(value as i64))
    } else {
        JsonNumber::from_f64(value).map_or(JsonValue::Null, JsonValue::Number)
    }
}

/// Normalizes every float inside `value` to JS integer/float form (`-3e2` -> `-300`).
pub fn normalize_numbers(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::Number(number) if number.is_f64() => {
            js_number(number.as_f64().unwrap_or(f64::NAN))
        }
        JsonValue::Array(items) => {
            JsonValue::Array(items.into_iter().map(normalize_numbers).collect())
        }
        JsonValue::Object(map) => {
            let normalized = map
                .into_iter()
                .map(|(key, entry)| (key, normalize_numbers(entry)))
                .collect();
            JsonValue::Object(normalized)
        }
        other => other,
    }
}

fn format_exponential(digits: &str, exponent: i64) -> String {
    let sign = if exponent < 0 { '-' } else { '+' };
    let abs_exp = exponent.abs();
    if digits.len() == 1 {
        format!("{digits}e{sign}{abs_exp}")
    } else {
        format!("{}.{}e{sign}{abs_exp}", &digits[..1], &digits[1..])
    }
}

fn format_decimal_body(digits: &str, decimal_pos: i64) -> String {
    let digit_count = digits.len() as i64;
    if digit_count <= decimal_pos && decimal_pos <= 21 {
        let zeros = "0".repeat((decimal_pos - digit_count) as usize);
        format!("{digits}{zeros}")
    } else if decimal_pos > 0 && decimal_pos <= 21 {
        let split = decimal_pos as usize;
        format!("{}.{}", &digits[..split], &digits[split..])
    } else if decimal_pos > -6 && decimal_pos <= 0 {
        let zeros = "0".repeat((-decimal_pos) as usize);
        format!("0.{zeros}{digits}")
    } else {
        format_exponential(digits, decimal_pos - 1)
    }
}

/// JavaScript `Number.prototype.toString()` with shortest round-tripping digits.
pub fn to_string(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }

    let sign = if value < 0.0 { "-" } else { "" };
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exp_str) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let digits: String = mantissa.chars().filter(|ch| *ch != '.').collect();
    let decimal_pos = exp_str.parse::<i64>().unwrap_or(0) + 1;
    format!("{sign}{}", format_decimal_body(&digits, decimal_pos))
}

/// Formats a [`JsonNumber`] using JavaScript `JSON.stringify` rules (integers beyond 2^53
/// round to their nearest IEEE-754 double).
pub fn json_number_to_string(number: &JsonNumber) -> String {
    const SAFE_LIMIT: u64 = 1 << 53;
    if let Some(unsigned) = number.as_u64() {
        if unsigned <= SAFE_LIMIT {
            return unsigned.to_string();
        }
    } else if let Some(signed) = number.as_i64()
        && signed.unsigned_abs() <= SAFE_LIMIT
    {
        return signed.to_string();
    }
    to_string(number.as_f64().unwrap_or(f64::NAN))
}

/// JavaScript `Number.prototype.toFixed(digits)` with half-away-from-zero rounding.
pub fn to_fixed(value: f64, digits: usize) -> String {
    if !value.is_finite() || value.abs() >= 1e21 {
        return to_string(value);
    }

    let exact = format!("{:.1100}", value.abs());
    let (integer_part, fractional_part) = exact.split_once('.').unwrap_or((&exact, ""));
    let mut kept = format!("{integer_part}{}", &fractional_part[..digits]).into_bytes();

    if fractional_part.as_bytes()[digits] >= b'5' {
        increment_ascii_digits(&mut kept);
    }

    let formatted = String::from_utf8(kept).unwrap_or_default();
    let split = formatted.len() - digits;
    let (whole, fraction) = formatted.split_at(split);
    let sign = if value < 0.0 { "-" } else { "" };

    if digits == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    }
}

fn increment_ascii_digits(digits: &mut Vec<u8>) {
    let mut cursor = digits.len();
    while cursor > 0 {
        cursor -= 1;
        if digits[cursor] == b'9' {
            digits[cursor] = b'0';
        } else {
            digits[cursor] += 1;
            return;
        }
    }
    digits.insert(0, b'1');
}

/// JavaScript `Math.round(value)`: rounds halves toward `+Infinity`.
pub fn round(value: f64) -> f64 {
    let floor_val = value.floor();
    if value - floor_val >= 0.5 {
        floor_val + 1.0
    } else {
        floor_val
    }
}

fn is_js_whitespace(ch: char) -> bool {
    (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}'
}

fn trim_js_whitespace(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn parse_radix_literal(text: &str) -> Option<f64> {
    const PREFIXES: [(&str, u32); 6] = [
        ("0x", 16),
        ("0X", 16),
        ("0o", 8),
        ("0O", 8),
        ("0b", 2),
        ("0B", 2),
    ];

    let (rest, radix) = PREFIXES
        .into_iter()
        .find_map(|(prefix, base)| text.strip_prefix(prefix).map(|tail| (tail, base)))?;

    if rest.is_empty() || !rest.chars().all(|ch| ch.is_digit(radix)) {
        return Some(f64::NAN);
    }

    let parsed = match u128::from_str_radix(rest, radix) {
        Ok(exact) => exact as f64,
        Err(_) => rest.chars().fold(0.0, |acc, ch| {
            acc * f64::from(radix) + f64::from(ch.to_digit(radix).unwrap_or(0))
        }),
    };
    Some(parsed)
}

fn is_valid_decimal_literal(text: &str) -> bool {
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(idx) => (&unsigned[..idx], Some(&unsigned[idx + 1..])),
        None => (unsigned, None),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let all_digits = |slice: &str| slice.bytes().all(|byte| byte.is_ascii_digit());
    let mantissa_ok =
        all_digits(int_part) && all_digits(frac_part) && !(int_part.is_empty() && frac_part.is_empty());
    let exponent_ok = exponent.is_none_or(|exp| {
        let stripped = exp.strip_prefix(['+', '-']).unwrap_or(exp);
        !stripped.is_empty() && all_digits(stripped)
    });
    mantissa_ok && exponent_ok
}

/// JavaScript `Number(text)`.
pub fn parse_js_number(text: &str) -> f64 {
    let trimmed = trim_js_whitespace(text);
    if trimmed.is_empty() {
        return 0.0;
    }

    match trimmed {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }

    if let Some(value) = parse_radix_literal(trimmed) {
        return value;
    }

    if is_valid_decimal_literal(trimmed) {
        trimmed.parse::<f64>().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_number_formatting_matches_v8() {
        assert_eq!(to_string(-0.0), "0");
        assert_eq!(to_string(1e21), "1e+21");
        assert_eq!(to_string(1e20), "100000000000000000000");
        assert_eq!(to_string(1e-7), "1e-7");
        assert_eq!(to_string(1e-6), "0.000001");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(2.5, 0), "3");
        assert_eq!(to_fixed(1.25, 1), "1.3");
        assert_eq!(to_fixed(-0.001, 2), "-0.00");
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(round(0.499_999_999_999_999_94), 0.0);
    }

    #[test]
    fn js_number_parsing_matches_ecmascript() {
        assert_eq!(parse_js_number(" \u{feff} "), 0.0);
        assert_eq!(parse_js_number("0x10"), 16.0);
        assert_eq!(parse_js_number("0o10"), 8.0);
        assert_eq!(parse_js_number("0b101"), 5.0);
        assert_eq!(parse_js_number("-Infinity"), f64::NEG_INFINITY);
        assert!(parse_js_number("1_000").is_nan());
        assert!(parse_js_number("-0x10").is_nan());
    }
}
