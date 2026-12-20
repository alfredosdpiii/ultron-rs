//! Differential parity of theme text styles against `fixtures/theme-styles-parity.json`.

use theme::styles::TextStyle;
use ultron_json::{JsonValue as Value, parse};

#[test]
fn text_styles_match_fixture() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/theme-styles-parity.json");
    let fx = parse(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    let cases = fx.get("cases").and_then(Value::as_array).expect("cases");
    assert_eq!(cases.len(), 240);
    for case in cases {
        let style = match case.get("style").and_then(Value::as_str).unwrap() {
            "bold" => TextStyle::Bold,
            "italic" => TextStyle::Italic,
            "underline" => TextStyle::Underline,
            "inverse" => TextStyle::Inverse,
            _ => TextStyle::Strikethrough,
        };
        let level = case.get("level").and_then(Value::as_u64).unwrap() as u8;
        let input = case.get("input").and_then(Value::as_str).unwrap();
        let output = case.get("output").and_then(Value::as_str).unwrap();
        assert_eq!(style.apply(input, level), output, "{case}");
    }
}

#[test]
fn text_styles_literal_examples() {
    assert_eq!(TextStyle::Bold.apply("x", 3), "\x1b[1mx\x1b[22m");
    assert_eq!(
        TextStyle::Inverse.apply("a\r\nb", 1),
        "\x1b[7ma\x1b[27m\r\n\x1b[7mb\x1b[27m"
    );
    assert_eq!(
        TextStyle::Italic.apply("a\x1b[23mb", 2),
        "\x1b[3ma\x1b[23m\x1b[3mb\x1b[23m"
    );
    assert_eq!(TextStyle::Underline.apply("plain", 0), "plain");
}
