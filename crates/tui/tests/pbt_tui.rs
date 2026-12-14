//! Seeded property tests for TUI lexer, ANSI wrapping, OSC 8 links, viewport mouse capture,
//! and stdin/paste/key/editor primitives.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use tui::{
    Component, FullscreenViewport, KeyContext, KeybindingsManager, Markdown, MarkdownOptions, MarkdownTheme,
    MouseButton, MouseDispatch, MouseEvent, MouseResult, MouseTarget, MouseTargets, PasteAction, Rect, ScrollView,
    Scrollbar, StdinBuffer, StdinEvent, StyleFn, ViewportInput, classify_paste, find_word_backward, find_word_forward,
    fuzzy_match, hyperlink, lex, link_target, markdown_tokens, openable_url, osc8_link_at_column, parse_key,
    plain_url_at_column, slice_with_width, strip_link_targets, truncate_to_width, tui_keybindings, visible_width,
    word_wrap_line, wrap_text_with_ansi,
};

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed ^ 0x9E37_79B9_7F4A_7C15)
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const UNICODE_FRAGMENTS: &[&str] = &[
    "a",
    "word",
    " ",
    "\t",
    "\n",
    "\r\n",
    "#",
    "## ",
    "### ",
    "> ",
    "- ",
    "1. ",
    "* ",
    "**",
    "__",
    "`",
    "```rust\n",
    "~~~",
    "|",
    "---",
    "===",
    "[",
    "]",
    "(",
    ")",
    "](https://example.com/a(b))",
    "\\",
    "<!--",
    "-->",
    "café",
    "naïve",
    "日本語",
    "한국어",
    "中文测试",
    "🔥",
    "👨‍👩‍👧‍👦",
    "🇺🇸",
    "e\u{0301}",
    "\u{200d}",
    "\u{2028}",
    "\u{2029}",
    "\u{0000}",
    "\x1b[31m",
    "\x1b[0m",
    "\x1b[1;38;5;208m",
    "\x1b]8;;https://example.com\x07",
    "\x1b]8;;\x07",
];

fn gen_markdown_doc(rng: &mut Rng, max_parts: usize) -> String {
    let count = 1 + rng.below(max_parts);
    let mut out = String::new();
    for _ in 0..count {
        out.push_str(rng.pick(UNICODE_FRAGMENTS));
    }
    out
}

fn plain_style() -> StyleFn {
    Box::new(|s: &str| s.to_string())
}

fn plain_theme() -> MarkdownTheme {
    MarkdownTheme {
        heading: plain_style(),
        link: plain_style(),
        link_url: plain_style(),
        code: plain_style(),
        code_block: plain_style(),
        code_block_border: plain_style(),
        quote: plain_style(),
        quote_border: plain_style(),
        hr: plain_style(),
        list_bullet: plain_style(),
        bold: plain_style(),
        italic: plain_style(),
        strikethrough: plain_style(),
        underline: plain_style(),
        highlight_code: None,
        code_block_indent: None,
        underline_links: false,
        link_targets: false,
    }
}

#[test]
fn pbt_marked_lexer_and_markdown_no_panic() {
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let doc = gen_markdown_doc(&mut rng, 48);
        let tokens = lex(&doc);
        let _ = markdown_tokens(&doc);
        let width = 1 + rng.below(100);
        let mut md = Markdown {
            tokens,
            padding_x: rng.below(3),
            padding_y: rng.below(2),
            theme: plain_theme(),
            style: None,
            options: MarkdownOptions {
                preserve_ordered_list_markers: rng.below(2) == 0,
                preserve_backslash_escapes: rng.below(2) == 0,
                hyperlinks: rng.below(2) == 0,
                raw_latex: rng.below(2) == 0,
            },
        };
        let rendered = md.render(width);
        for line in &rendered {
            assert!(
                !line.contains('\n'),
                "seed {seed}: rendered markdown line contains newline: {line:?}"
            );
        }
    }
}

#[test]
fn pbt_ansi_wrap_and_width_invariants() {
    const PIECES: &[&str] = &[
        "hello",
        "world",
        " ",
        "  ",
        "日本語",
        "한국어",
        "🔥",
        "👨‍👩‍👧‍👦",
        "café",
        "e\u{0301}",
        "\x1b[32m",
        "\x1b[1;34m",
        "\x1b[0m",
        "https://example.com/very/long/path?x=1&y=2",
        "a-b-c",
        "foo_bar_baz",
        "\t",
    ];
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(30);
        let mut text = String::new();
        for _ in 0..n {
            text.push_str(rng.pick(PIECES));
        }
        let width = 1 + rng.below(60);

        let wrapped = wrap_text_with_ansi(&text, width);
        assert!(!wrapped.is_empty(), "seed {seed}: wrap produced no lines");
        // Single wide graphemes (width 2) and tabs (width 3) are indivisible.
        let limit = width.max(3);
        for line in &wrapped {
            assert!(!line.contains('\n'), "seed {seed}: wrapped line contains newline");
            assert!(
                visible_width(line) <= limit,
                "seed {seed}: wrapped width {} > {limit} (requested {width}) for {line:?}",
                visible_width(line)
            );
        }

        let truncated = truncate_to_width(&text, width, "…", false);
        assert!(visible_width(&truncated) <= width.max(1));

        let start = rng.below(width + 5);
        let slice_len = rng.below(width + 5);
        let (sliced_strict, strict_w) = slice_with_width(&text, start, slice_len, true);
        assert_eq!(
            visible_width(&sliced_strict),
            strict_w,
            "seed {seed}: strict width mismatch"
        );
        assert!(strict_w <= slice_len, "seed {seed}: strict slice exceeded {slice_len}");
        let (sliced_loose, loose_w) = slice_with_width(&text, start, slice_len, false);
        assert_eq!(
            visible_width(&sliced_loose),
            loose_w,
            "seed {seed}: loose width mismatch"
        );
        assert!(
            loose_w <= slice_len + 2,
            "seed {seed}: loose slice exceeded {slice_len} + 2"
        );

        let plain_line: String = text.chars().filter(|c| *c != '\x1b' && *c != '\n').collect();
        let chunks = word_wrap_line(&plain_line, width);
        assert!(!chunks.is_empty(), "seed {seed}: word_wrap_line returned empty");
        for chunk in &chunks {
            assert!(plain_line.is_char_boundary(chunk.start) && plain_line.is_char_boundary(chunk.end));
            assert!(chunk.start <= chunk.end);
        }
    }
}

#[test]
fn pbt_osc8_links_and_url_extraction() {
    const SAFE_SCHEMES: &[&str] = &["http://", "https://", "mailto:"];
    const UNSAFE_SCHEMES: &[&str] = &[
        "javascript:",
        "file://",
        "data:",
        "ftp://",
        "ssh://",
        "vbscript:",
        "tel:",
        "",
        "http:",
    ];
    const PATH_PARTS: &[&str] = &[
        "example.com",
        "github.com/org/repo/pull/42",
        "a.b/c?x=1&y=2#frag",
        "user@example.com",
        "site.org/path_(paren)",
        "a.io/q=hello",
    ];
    const TRAILING_PUNCT: &[&str] = &["", ".", ",", ";", ":", "!", "?", ")", "]", ">", "'", "\""];

    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let scheme = rng.pick(SAFE_SCHEMES);
        let body = rng.pick(PATH_PARTS);
        let url = format!("{scheme}{body}");
        assert!(openable_url(&url), "seed {seed}: safe URL rejected: {url:?}");

        let unsafe_url = format!("{}{}", rng.pick(UNSAFE_SCHEMES), body);
        assert!(
            !openable_url(&unsafe_url),
            "seed {seed}: unsafe URL accepted: {unsafe_url:?}"
        );

        let dirty_url = format!("https://example.com/\x07\x1b\n\r\x00path{seed}");
        let linked = hyperlink("click", &dirty_url);
        assert!(!linked.contains('\n') && !linked.contains('\r') && !linked.contains('\0'));

        let label = format!("prefix {} suffix", "x".repeat(1 + rng.below(30)));
        let tagged = link_target(&label, &url);
        assert_eq!(strip_link_targets(&tagged), label);
        let width = 8 + rng.below(24);
        for row in wrap_text_with_ansi(&tagged, width) {
            assert!(visible_width(&row) <= width.max(2));
        }

        if *scheme != "mailto:" {
            let punct = rng.pick(TRAILING_PUNCT);
            let prefix = "see ";
            let line = format!("{prefix}{url}{punct} done");
            let col = prefix.len() + rng.below(url.len());
            assert_eq!(
                plain_url_at_column(&line, col).as_deref(),
                Some(url.as_str()),
                "seed {seed}: plain_url_at_column({line:?}, {col}) mismatch"
            );

            let osc_line = format!("go {} ok", hyperlink("link", &url));
            let col = 3 + rng.below(4);
            assert_eq!(osc8_link_at_column(&osc_line, col).as_deref(), Some(url.as_str()));
        }
    }
}

struct InteractiveBox {
    events: Arc<Mutex<Vec<(usize, MouseButton)>>>,
}

impl MouseTargets for InteractiveBox {
    fn dispatch_at(&mut self, event: &MouseEvent) -> Option<MouseDispatch> {
        if event.screen_y >= 0 && event.screen_y < 3 && event.screen_x >= 0 && event.screen_x < 30 {
            let target = MouseTarget {
                id: 7,
                origin_x: 0,
                origin_y: 0,
                width: 30,
                height: 3,
            };
            self.events.lock().unwrap().push((target.id, event.button));
            return Some(MouseDispatch {
                result: MouseResult {
                    handled: Some(true),
                    ..MouseResult::default()
                },
                target,
            });
        }
        None
    }

    fn dispatch_to(&mut self, target: &MouseTarget, event: &MouseEvent) -> Option<MouseDispatch> {
        self.events.lock().unwrap().push((target.id, event.button));
        Some(MouseDispatch {
            result: MouseResult {
                handled: Some(true),
                ..MouseResult::default()
            },
            target: *target,
        })
    }
}

fn gen_mouse_seq(rng: &mut Rng) -> String {
    let col = 1 + rng.below(42);
    let row = 1 + rng.below(6);
    match rng.below(7) {
        0 => format!("\x1b[<0;{col};{row}M"),
        1 => format!("\x1b[<0;{col};{row}m"),
        2 => format!("\x1b[<32;{col};{row}M"),
        3 => format!("\x1b[<35;{col};{row}M"),
        4 => format!("\x1b[<8;{col};{row}M"),
        5 => format!("\x1b[<8;{col};{row}m"),
        _ => format!("\x1b[<64;{col};{row}M"),
    }
}

fn run_viewport_seed(seed: u64, keys: &KeybindingsManager, now: Instant) {
    let mut rng = Rng::new(seed);
    let opened: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let opened_cb = Arc::clone(&opened);

    let mut view = FullscreenViewport::new(ScrollView::new(true, Scrollbar::Hidden));
    view.link_hover = true;
    view.open_url = Some(Arc::new(move |u: &str| {
        opened_cb.lock().unwrap().push(u.to_string());
    }));
    view.set_size(40, 6);

    let lines = vec![
        "see https://example.com/alpha here".to_string(),
        format!("and {} there", hyperlink("beta", "https://example.com/beta")),
        "plain interactive row".to_string(),
        "outside target row https://example.com/gamma".to_string(),
    ];
    let rect = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 5,
    };
    let mut targets = InteractiveBox {
        events: Arc::new(Mutex::new(Vec::new())),
    };

    let mut screen = view.layout(lines.clone(), rect);
    screen.push("> dock".to_string());
    let _ = view.finish_frame(screen, 40, 6);

    for _ in 0..100 {
        let seq = gen_mouse_seq(&mut rng);
        let _res: ViewportInput = view.handle_input_with(&seq, keys, now, &mut targets);
        if rng.below(5) == 0 {
            let mut screen = view.layout(lines.clone(), rect);
            screen.push("> dock".to_string());
            let frame = view.finish_frame(screen, 40, 6);
            assert_eq!(frame.len(), 6, "seed {seed}: frame height changed");
        }
    }

    for u in opened.lock().unwrap().iter() {
        assert!(openable_url(u), "seed {seed}: viewport opened non-openable url {u:?}");
    }
}

#[test]
fn pbt_viewport_mouse_state_machine() {
    let keys = KeybindingsManager::new(tui_keybindings(), Default::default(), KeyContext::default());
    let now = Instant::now();
    for seed in 0..60_u64 {
        run_viewport_seed(seed, &keys, now);
    }
}

#[test]
fn pbt_stdin_paste_keys_and_editor_invariants() {
    const TOKENS: &[&str] = &[
        "a",
        "Z",
        " ",
        "\r",
        "\n",
        "\x1ba",
        "\x1b[A",
        "\x1b[1;5C",
        "\x1b[200~hello world\x1b[201~",
        "\x1b[<0;5;3M",
        "日本語",
        "🔥",
        "foo_bar",
        "/tmp/img.png",
        "hello\nline2",
    ];
    let ctx = KeyContext::default();
    for seed in 0..250_u64 {
        let mut rng = Rng::new(seed);
        let n = 1 + rng.below(20);
        let mut stream = String::new();
        for _ in 0..n {
            stream.push_str(rng.pick(TOKENS));
        }
        let mut whole_buf = StdinBuffer::new();
        let mut whole_ev = whole_buf.process(&stream);
        whole_ev.extend(whole_buf.flush().into_iter().map(StdinEvent::Data));

        // Split on valid UTF-8 char boundaries; process_bytes maps lone high bytes to legacy ESC+meta.
        let mut cuts: Vec<usize> = stream.char_indices().map(|(i, _)| i).collect();
        cuts.push(stream.len());
        let mut chunk_buf = StdinBuffer::new();
        let mut chunk_ev = Vec::new();
        let mut idx = 0;
        while idx + 1 < cuts.len() {
            let next_idx = (idx + 1 + rng.below(4)).min(cuts.len() - 1);
            chunk_ev.extend(chunk_buf.process(&stream[cuts[idx]..cuts[next_idx]]));
            idx = next_idx;
        }
        chunk_ev.extend(chunk_buf.flush().into_iter().map(StdinEvent::Data));
        assert_eq!(
            whole_ev, chunk_ev,
            "seed {seed}: StdinBuffer chunking changed events for {stream:?}"
        );

        let _ = parse_key(&stream, ctx);
        let paste_action = classify_paste(&stream);
        let _ = matches!(paste_action, PasteAction::Attach(_) | PasteAction::Text(_));

        let needle = rng.pick(TOKENS);
        let m = fuzzy_match(needle, &stream);
        if m.matches {
            assert!(m.score.is_finite(), "seed {seed}: non-finite fuzzy score");
        }

        let text = stream.replace('\x1b', " ");
        let char_offsets: Vec<usize> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(text.len()))
            .collect();
        let start = *rng.pick(&char_offsets);
        let fwd = find_word_forward(&text, start);
        let bwd = find_word_backward(&text, start);
        assert!(fwd <= text.len() && text.is_char_boundary(fwd) && fwd >= start);
        assert!(bwd <= start && text.is_char_boundary(bwd));
    }
}
