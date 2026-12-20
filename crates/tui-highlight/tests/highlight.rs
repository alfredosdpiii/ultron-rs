//! Integration tests for syntax highlighting, streaming parity, theme mapping, and `hljs`.

use theme::Fg;
use tui_highlight::{
    HighlightColors, HighlightStream, highlight_code, highlight_lines, hljs, supports_language,
    warm, warmed,
};

fn marker_colors() -> HighlightColors {
    let tag = |label: &str| label.to_string();
    HighlightColors {
        comment: tag("<c>"),
        keyword: tag("<k>"),
        function: tag("<f>"),
        variable: tag("<v>"),
        string: tag("<s>"),
        number: tag("<n>"),
        r#type: tag("<t>"),
        operator: tag("<o>"),
        punctuation: tag("<p>"),
        inserted: tag("<+>"),
        deleted: tag("<->"),
    }
}

#[test]
fn stream_chunks_match_whole_text() {
    let code = "def f():\n\t\"\"\"doc\n\tstring\"\"\"\n\treturn 1\n";
    let whole = highlight_code(code, Some("python"), &marker_colors());
    let mut stream = HighlightStream::new(Some("python"), marker_colors());
    assert!(stream.supported());

    let chunked: String = [
        "def f():\n",
        "\t\"\"\"doc\n\tstring\"\"\"\n",
        "\treturn 1\n",
    ]
    .iter()
    .map(|chunk| stream.push(chunk))
    .collect();
    assert_eq!(chunked, whole);

    let mut unsupported = HighlightStream::new(Some("no-such-lang"), marker_colors());
    assert!(!unsupported.supported());
    assert_eq!(unsupported.push("x = 1\n"), "x = 1\n");
}

#[test]
fn maps_scopes_to_categories() {
    let palette = marker_colors();
    let py = highlight_code(
        "def greet(name):\n    return \"hi\" + 42  # done\n",
        Some("py"),
        &palette,
    );
    for marker in [
        "<k>def\x1b[39m",
        "<f>greet\x1b[39m",
        "<s>hi\x1b[39m",
        "<n>42\x1b[39m",
        "<c># done\x1b[39m",
        "<k>return\x1b[39m",
    ] {
        assert!(py.contains(marker), "{marker:?} missing in {py:?}");
    }

    let rust = highlight_code(
        "struct Foo;\nfn main() { let count: u32 = 1; }\n",
        Some("rs"),
        &palette,
    );
    for marker in [
        "<t>Foo\x1b[39m",
        "<k>fn\x1b[39m",
        "<f>main\x1b[39m",
        "<k>u32\x1b[39m",
        "<n>1\x1b[39m",
        "<k>let\x1b[39m",
    ] {
        assert!(rust.contains(marker), "{marker:?} missing in {rust:?}");
    }

    let diff = highlight_code(
        "--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n",
        Some("diff"),
        &palette,
    );
    assert!(diff.contains("<+>+new"), "{diff:?}");
    assert!(diff.contains("<->-old"), "{diff:?}");

    for line in highlight_lines("a = 'x'\nb = 2\n", Some("python"), &palette) {
        let open_count = line.matches('<').count();
        let close_count = line.matches("\x1b[39m").count();
        assert_eq!(open_count, close_count, "{line:?}");
    }

    assert_eq!(highlight_code("plain", None, &palette), "plain");
    assert_eq!(highlight_code("plain", Some("klingon"), &palette), "plain");
    assert!(supports_language("rust") && supports_language("RS") && supports_language("ts"));
    assert!(!supports_language("klingon"));
}

#[test]
fn typescript_and_nix_highlight() {
    let palette = marker_colors();
    let early = highlight_code("const value = 1;\n", Some("ts"), &palette);
    assert!(early.contains("<k>const") || warmed(), "{early:?}");

    warm();
    assert!(warmed());
    assert!(supports_language("ts") && supports_language("nix"));

    let ts_code = concat!(
        "function icons(): Record<\"close\" | \"hunk\", string> {\n",
        "\treturn {};\n",
        "}\n",
        "function chip(label: string): string {\n",
        "\tconst text = ` ${label} `;\n",
        "\treturn text;\n",
        "}\n",
        "const zzz = 1;\n",
    );
    let out = highlight_code(ts_code, Some("ts"), &palette);
    let last = out.lines().last().unwrap();
    assert!(last.contains("<k>const"), "missing keyword: {last}");
    assert!(last.contains("<n>1"), "missing number: {last}");
    assert!(!last.contains("<s>const"), "string leaked: {last}");

    let nix_code = concat!(
        "{ pkgs ? import <nixpkgs> {} }:\n",
        "let message = \"hello\"; in pkgs.writeText \"msg\" message # greeting\n",
    );
    let nix = highlight_code(nix_code, Some("nix"), &palette);
    assert!(nix.contains("<k>let"), "{nix}");
    assert!(nix.contains("<s>hello"), "{nix}");
    assert!(nix.contains("<c># greeting"), "{nix}");

    let tsx = highlight_code(
        "const View = () => <div className=\"x\">{y}</div>;\n",
        Some("tsx"),
        &palette,
    );
    assert!(tsx.contains("<k>const"), "{tsx}");
}

#[test]
fn theme_colors_and_hljs_python() {
    let json = theme::builtin_theme_json("dark").unwrap();
    let dark = theme::create_theme(&json, theme::ColorMode::Truecolor, None).unwrap();
    let colors = HighlightColors::from_theme(&dark);
    assert_eq!(colors.keyword, dark.fg_ansi(Fg::SyntaxKeyword));
    assert_eq!(colors.inserted, dark.fg_ansi(Fg::ToolDiffAdded));

    let lines = highlight_lines("x = 1\ny", Some("python"), &marker_colors());
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("<n>1\x1b[39m"));

    assert!(hljs::supports_language("python"));
    assert!(hljs::supports_language("py"));
    assert!(!hljs::supports_language("klingon"));

    let tokens = hljs::highlight("def add(x, y):\n    return x + y\n", "python").unwrap();
    let has_keyword = tokens.iter().any(|tok| match tok {
        hljs::Token::Open(scope) => *scope == "keyword",
        _ => false,
    });
    assert!(has_keyword, "expected keyword scope in {tokens:?}");
}
