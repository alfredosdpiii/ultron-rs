//! Integration tests for `marked` lexing and `markdown` rendering.

use tui_ansi::utils::{strip_link_targets, strip_terminal_sequences};
use tui_highlight::{
    DefaultTextStyle, Markdown, MarkdownOptions, MarkdownTheme, Token, lex, lex_work,
    markdown_tokens,
};

fn plain_theme() -> MarkdownTheme {
    let identity = || Box::new(|text: &str| text.to_string());
    MarkdownTheme {
        heading: identity(),
        link: identity(),
        link_url: identity(),
        code: identity(),
        code_block: identity(),
        code_block_border: identity(),
        quote: identity(),
        quote_border: identity(),
        hr: identity(),
        list_bullet: identity(),
        bold: Box::new(|text| format!("**{text}**")),
        italic: Box::new(|text| format!("_{text}_")),
        strikethrough: Box::new(|text| format!("~~{text}~~")),
        underline: Box::new(|text| format!("__{text}__")),
        code_block_indent: None,
        highlight_code: None,
        underline_links: false,
        link_targets: false,
    }
}

fn render_markdown(source: &str, width: usize, options: MarkdownOptions) -> Vec<String> {
    let tokens = markdown_tokens(source);
    let mut widget = Markdown {
        tokens,
        padding_x: 0,
        padding_y: 0,
        theme: plain_theme(),
        style: Some(DefaultTextStyle::default()),
        options,
    };
    widget.render(width)
}

#[test]
fn lexes_gfm_blocks_and_inline() {
    let doc = concat!(
        "# Title\n\n",
        "Hello **world** and *italics* and ~~old~~ and `code`.\n\n",
        "- [x] done\n",
        "- [ ] todo\n\n",
        "```rust\n",
        "fn main() {}\n",
        "```\n",
    );
    let tokens = lex(doc);

    let has_heading = tokens
        .iter()
        .any(|tok| matches!(tok, Token::Heading { depth: 1, .. }));
    let has_list = tokens
        .iter()
        .any(|tok| matches!(tok, Token::List { ordered: false, items, .. } if items.len() == 2));
    let has_code = tokens.iter().any(|tok| {
        matches!(
            tok,
            Token::Code {
                lang: Some(lang),
                text,
                ..
            } if lang == "rust" && text == "fn main() {}"
        )
    });

    assert!(has_heading, "missing heading in {tokens:?}");
    assert!(has_list, "missing list in {tokens:?}");
    assert!(has_code, "missing code block in {tokens:?}");
    assert!(lex_work() > 0);
}

#[test]
fn renders_headings_lists_and_tables() {
    let source = concat!(
        "## Summary\n\n",
        "- first item\n",
        "- second item\n\n",
        "| Key | Value |\n",
        "| --- | --- |\n",
        "| a | 1 |\n",
    );
    let lines = render_markdown(source, 60, MarkdownOptions::default());
    let joined = lines.join("\n");

    assert!(joined.contains("Summary"), "{joined}");
    assert!(joined.contains("first item"), "{joined}");
    assert!(joined.contains("second item"), "{joined}");
    assert!(joined.contains("Key"), "{joined}");
    assert!(joined.contains("Value"), "{joined}");
}

#[test]
fn renders_links_and_osc8_hyperlinks() {
    let source = "Visit [Example](https://example.com) now.";
    let plain = render_markdown(source, 80, MarkdownOptions::default()).join("\n");
    let stripped = strip_link_targets(&plain);
    assert!(stripped.contains("Example"), "{stripped}");

    let osc8_opts = MarkdownOptions {
        hyperlinks: true,
        ..MarkdownOptions::default()
    };
    let osc8 = render_markdown(source, 80, osc8_opts).join("\n");
    assert!(
        osc8.contains("\x1b]8;;https://example.com\x1b\\"),
        "{osc8:?}"
    );
    assert!(strip_terminal_sequences(&osc8).contains("Example"));
}

#[test]
fn renders_inline_and_block_latex() {
    let source = "Inline $x^2 + y^2$ math.\n\n$$\n\\frac{a}{b}\n$$\n";
    let rendered = render_markdown(source, 60, MarkdownOptions::default()).join("\n");
    assert!(rendered.contains("x² + y²"), "{rendered}");
    assert!(rendered.contains('─'), "{rendered}");

    let raw_opts = MarkdownOptions {
        raw_latex: true,
        ..MarkdownOptions::default()
    };
    let raw = render_markdown(source, 60, raw_opts).join("\n");
    assert!(raw.contains("$x^2 + y^2$"), "{raw}");
    assert!(raw.contains("\\frac{a}{b}"), "{raw}");
}

#[test]
fn trims_partial_closing_code_fence() {
    let tokens = markdown_tokens("```python\nx = 1\n``");
    let code_text = tokens.iter().find_map(|tok| match tok {
        Token::Code { text, .. } => Some(text.as_str()),
        _ => None,
    });
    assert_eq!(code_text, Some("x = 1"));
    assert!(markdown_tokens("   \n\t  ").is_empty());
}
