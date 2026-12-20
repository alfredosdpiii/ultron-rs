//! Integration tests for Unicode word segmentation (`word_segments`).

use tui_highlight::word_segments;

fn format_segments(line: &str) -> String {
    word_segments(line)
        .into_iter()
        .map(|(text, word)| {
            if word {
                text.to_string()
            } else {
                format!("·{text}")
            }
        })
        .collect::<Vec<_>>()
        .join("|")
}

#[test]
fn segments_ascii_words_and_numbers() {
    assert_eq!(
        format_segments("hello, world! don't stop 3.14 foo_bar"),
        "hello|·,|· |world|·!|· |don't|· |stop|· |3.14|· |foo_bar"
    );
    assert_eq!(format_segments("a\r\nb\nc"), "a|·\r\n|b|·\n|c");
    assert_eq!(format_segments(""), "");
}

#[test]
fn segments_rule_statuses_like_icu() {
    assert_eq!(
        format_segments("々 〆 _ a\u{200D}🙂"),
        "·々|· |〆|· |·_|· |·a\u{200D}🙂"
    );
    assert_eq!(
        format_segments("한\u{0301}한 한a"),
        "·한\u{0301}|한|· |한|a"
    );
}

#[test]
fn segments_cjk_katakana_and_hangul() {
    let katakana = word_segments("キャッシュメモリ");
    assert_eq!(katakana, vec![("キャッシュメモリ", true)]);

    let mixed = word_segments("カタカナ接続");
    assert_eq!(mixed[0], ("カタカナ", true));
    assert!(mixed.iter().all(|(_, is_word)| *is_word));

    let hangul = word_segments("안녕하세요 world");
    assert_eq!(
        hangul,
        vec![("안녕하세요", true), (" ", false), ("world", true)]
    );
}

#[test]
fn segments_hebrew_and_regional_flags() {
    let hebrew = word_segments("שלום עולם");
    assert_eq!(hebrew, vec![("שלום", true), (" ", false), ("עולם", true)]);

    let flag = word_segments("🇺🇸 ok");
    assert_eq!(flag, vec![("🇺🇸", false), (" ", false), ("ok", true)]);
}
