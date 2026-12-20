//! JavaScript number semantics: `String(x)`, `toFixed`, `Math.round`, `Number(text)`,
//! `Number.parseFloat`, and safe integers.

use ultron_json::JsonNumber;

pub use ultron_json::number::{
    MAX_SAFE_INTEGER, is_safe_integer, json_number_to_string as json_to_string,
    parse_js_number as parse, round, safe_integer, to_fixed, to_string,
};

/// Returns the IEEE-754 double `JSON.parse` holds for a JSON number.
pub(crate) fn json_value(number: &JsonNumber) -> f64 {
    if let Some(signed) = number.as_i64() {
        return signed as f64;
    }
    if let Some(unsigned) = number.as_u64() {
        return unsigned as f64;
    }
    number.as_f64().unwrap_or(f64::NAN)
}

fn scan_ascii_digits(bytes: &[u8], index: &mut usize) -> bool {
    let start = *index;
    while bytes.get(*index).is_some_and(u8::is_ascii_digit) {
        *index += 1;
    }
    *index > start
}

fn scan_exponent(bytes: &[u8], index: &mut usize) {
    if !matches!(bytes.get(*index), Some(b'e' | b'E')) {
        return;
    }
    let mut next = *index + 1;
    if matches!(bytes.get(next), Some(b'+' | b'-')) {
        next += 1;
    }
    if scan_ascii_digits(bytes, &mut next) {
        *index = next;
    }
}

/// JavaScript `Number.parseFloat`: longest decimal prefix after leading whitespace.
pub fn parse_float(text: &str) -> f64 {
    let trimmed = crate::string::trim(text);
    let bytes = trimmed.as_bytes();
    let mut index = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));

    if trimmed[index..].starts_with("Infinity") {
        return if bytes.first() == Some(&b'-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }

    let mut has_digits = scan_ascii_digits(bytes, &mut index);
    if bytes.get(index) == Some(&b'.') {
        let mut next = index + 1;
        if scan_ascii_digits(bytes, &mut next) || has_digits {
            has_digits = true;
            index = next;
        }
    }

    if !has_digits {
        return f64::NAN;
    }

    scan_exponent(bytes, &mut index);
    trimmed[..index]
        .trim_end_matches('.')
        .parse()
        .unwrap_or(f64::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ultron_json::JsonValue;

    #[test]
    fn parse_float_cases() {
        assert_eq!(parse_float("1.5"), 1.5);
        assert_eq!(parse_float("  2s"), 2.0);
        assert_eq!(parse_float("1e3x"), 1000.0);
        assert_eq!(parse_float(".5"), 0.5);
        assert_eq!(parse_float("5."), 5.0);
        assert_eq!(parse_float("-Infinity"), f64::NEG_INFINITY);
        assert!(parse_float("Thu, 01 Jan").is_nan());
        assert!(parse_float(".").is_nan());
    }

    #[test]
    fn parse_js_cases() {
        let cases: [(&str, Option<f64>); 12] = [
            ("", Some(0.0)),
            (" 12 ", Some(12.0)),
            ("0x1F", Some(31.0)),
            ("0o17", Some(15.0)),
            ("0b101", Some(5.0)),
            ("-0x10", None),
            ("1_000", None),
            ("inf", None),
            ("Infinity", Some(f64::INFINITY)),
            (" \u{a0}\u{feff}7\u{2028}", Some(7.0)),
            ("\u{85}7", None),
            ("0x20000000000001", Some(9_007_199_254_740_992.0)),
        ];
        for (input, expected) in cases {
            let got = parse(input);
            assert_eq!((!got.is_nan()).then_some(got), expected, "{input:?}");
        }
    }

    #[test]
    fn safe_integer_bounds() {
        assert_eq!(safe_integer(&JsonValue::from(9_007_199_254_740_991u64)), Some(MAX_SAFE_INTEGER));
        assert_eq!(safe_integer(&JsonValue::from(-9_007_199_254_740_991i64)), Some(-MAX_SAFE_INTEGER));
        assert_eq!(safe_integer(&JsonValue::from(9_007_199_254_740_992u64)), None);
        assert_eq!(safe_integer(&JsonValue::from(1.0)), Some(1));
        assert_eq!(safe_integer(&JsonValue::from(-0.0)), Some(0));
        assert_eq!(safe_integer(&JsonValue::from(1.5)), None);
        assert_eq!(safe_integer(&JsonValue::from("1")), None);
    }

    #[test]
    fn to_fixed_rounding() {
        assert_eq!(to_fixed(2.25, 1), "2.3");
        assert_eq!(to_fixed(1.005, 2), "1.00");
        assert_eq!(to_fixed(9.995, 2), "9.99");
        assert_eq!(to_fixed(-0.0, 1), "0.0");
        assert_eq!(to_fixed(-0.001, 1), "-0.0");
        assert_eq!(to_fixed(1e21, 2), "1e+21");
    }
}
