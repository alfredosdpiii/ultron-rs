use tui_ansi::*;

fn lines(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_string).collect()
}

#[test]
fn strip_and_extract_ansi_sequences() {
    let styled = "\x1b[31mhello\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x07";
    assert_eq!(strip_terminal_sequences(styled), "hello link");
    assert_eq!(ansi_len(styled, 0), Some(5));
    assert_eq!(extract_ansi_code(styled, 0), Some("\x1b[31m"));
    assert_eq!(extract_ansi_code("plain", 0), None);

    let bg = "\x1b[48;2;10;20;30mtext\x1b[31mred";
    assert_eq!(get_active_background_ansi(bg), "\x1b[48;2;10;20;30m");
    assert_eq!(get_active_background_ansi("\x1b[41mhi\x1b[0m"), "");
}

#[test]
fn link_target_wrap_and_strip() {
    let linked = link_target("click here", "https://example.com/a");
    assert_eq!(strip_link_targets(&linked), "click here");
    assert_eq!(visible_width(&linked), 10);

    // Control characters in URLs are rejected so OSC 8 cannot be closed early.
    assert_eq!(link_target("bad", "https://ex.com\x07evil"), "bad");

    let wrapped = wrap_text_with_ansi(&linked, 6);
    assert_eq!(wrapped.len(), 2);
    assert_eq!(strip_link_targets(&wrapped[0]), "click");
    assert_eq!(strip_link_targets(&wrapped[1]), "here");
}

#[test]
fn visible_width_script_cases() {
    let cases = [
        ("\t\x1b[31m界\x1b[0m", 5),
        ("र्क", 2),
        ("नेटवर्क", 5),
        ("सर्वाधिकार सुरक्षित। ऑर्डर पर क्लिक करें", 33),
        ("ര്‍ക", 2),
        ("e\u{301}", 1),
        ("čřžůú", 5),
        ("ᜠ᜴", 1),
        ("가〮", 2),
        ("ネットワーク", 12),
        ("か\u{3099}", 2),
        ("ကာ", 2),
        ("ကို", 1),
        ("က္", 1),
        ("ำ", 1),
        ("กำ", 2),
        ("ກຳ", 2),
        ("🇺", 2),
    ];
    for (sample, expected) in cases {
        assert_eq!(visible_width(sample), expected, "{sample:?}");
    }
    assert_eq!(normalize_terminal_output("ำ"), "ํา");
    assert_eq!(normalize_terminal_output("ຳ"), "ໍາ");
    assert_eq!(normalize_terminal_output("\x1b[31m\t"), "\x1b[31m   ");
    assert!(is_cjk_break('界'));
    assert!(!is_cjk_break('a'));
    assert!(is_cjk_punctuation('。'));
}

#[test]
fn truncate_closes_bel_osc8_link() {
    let open = "\x1b]8;;https://example.com\x07";
    let close = "\x1b]8;;\x07";
    let text = format!("{open}some-longer-label-here{close}");
    assert_eq!(
        truncate_to_width(&text, 15, "...", false),
        format!("{open}some-longer-{close}\x1b[0m...\x1b[0m")
    );
}

#[test]
fn truncate_wide_ellipsis_and_padding() {
    assert_eq!(truncate_to_width("abcdef", 1, "🙂", false), "");
    assert_eq!(truncate_to_width("abcdef", 2, "🙂", false), "\x1b[0m🙂\x1b[0m");
    assert_eq!(truncate_to_width("a", 2, "🙂", false), "a");
    assert_eq!(truncate_to_width("界", 2, "🙂", false), "界");
    assert_eq!(
        truncate_to_width("🙂\t界 \x1b_abc\x07", 7, "…", true),
        "🙂\t\x1b[0m…\x1b[0m "
    );
    assert_eq!(
        visible_width(&truncate_to_width("🙂界🙂界🙂界", 8, "…", true)),
        8
    );
}

#[test]
fn truncate_large_unicode_stays_in_width() {
    let text = "🙂界".repeat(10_000);
    let out = truncate_to_width(&text, 40, "…", false);
    assert!(visible_width(&out) <= 40);
    assert!(out.ends_with("…\x1b[0m"));
}

#[test]
fn wrap_carries_ansi_styles_across_lines() {
    let text = "\x1b[31;4mhello world again\x1b[0m";
    let wrapped = wrap_text_with_ansi(text, 10);
    assert_eq!(wrapped.len(), 3);
    assert!(wrapped[0].ends_with("\x1b[24m"));
    assert!(wrapped[1].starts_with("\x1b[4;31m"));
    assert_eq!(strip_terminal_sequences(&wrapped[0]), "hello");
    assert_eq!(strip_terminal_sequences(&wrapped[1]), "world");
    assert_eq!(strip_terminal_sequences(&wrapped[2]), "again");
}

#[test]
fn slice_with_width_and_background() {
    let line = "\x1b[32mhello界world\x1b[0m";
    let (sliced, width) = slice_with_width(line, 4, 4, true);
    assert_eq!(strip_terminal_sequences(&sliced), "o界w");
    assert_eq!(width, 4);
    assert!(sliced.starts_with("\x1b[32m"));

    let (strict_cut, strict_width) = slice_with_width("a界b", 0, 2, true);
    assert_eq!(strict_cut, "a");
    assert_eq!(strict_width, 1);

    let padded = apply_background_to_line("hi", 5, &|seg| format!("[{seg}]"));
    assert_eq!(padded, "[hi   ]");
}

#[test]
fn frame_cursor_and_kitty_helpers() {
    let mut rows = vec!["first".into(), format!("ab{CURSOR_MARKER}cd")];
    assert_eq!(extract_cursor(&mut rows), Some((1, 2)));
    assert_eq!(rows[1], "abcd");
    assert_eq!(extract_cursor(&mut rows), None);

    let kitty_line = "\x1b_Ga=T,f=100,i=77,r=4;AAAA\x1b\\";
    assert!(is_image_line(kitty_line));
    assert!(is_image_line("\x1b]1337;File=inline=1:AA==\x07"));
    assert!(!is_image_line("plain text"));
    let (at, controls, payload) = kitty_command(kitty_line).expect("kitty command");
    assert_eq!(at, 0);
    assert_eq!(controls, "a=T,f=100,i=77,r=4");
    assert_eq!(&kitty_line[payload..], "AAAA\x1b\\");
}

#[test]
fn kitty_metadata_placement_and_crop() {
    let meta = KittyImageMetadata {
        image_id: 9001,
        columns: 10,
        rows: 4,
        width_px: 100,
        height_px: 80,
    };
    register_kitty_image_metadata(meta);
    let line = "\x1b_Ga=T,f=100,i=9001,c=10,r=4,q=2;AAAA\x1b\\";
    assert_eq!(kitty_image_metadata(line), Some(meta));

    let placement = kitty_image_placement(line).expect("placement");
    assert_eq!(placement.image_id, 9001);
    assert_eq!(placement.sequence, "\x1b_Ga=p,q=2,i=9001,c=10,r=4\x1b\\");

    let cropped = crop_kitty_image_line(line, 1, 2);
    assert!(cropped.contains("y=20,h=40,r=2;AAAA"));

    let mut alt = AltScreen::new();
    alt.image_protocol = Some(ImageProtocol::Kitty);
    alt.enter();
    let frame1 = alt.paint(&[line.to_string(), "hi".into()], 20, 2);
    assert!(frame1.contains(";AAAA\x1b\\"));
    let frame2 = alt.paint(&[line.to_string(), "yo".into()], 20, 2);
    assert!(!frame2.contains(DELETE_ALL_KITTY_PLACEMENTS));
    let frame3 = alt.paint(&["yo".into(), line.to_string()], 20, 2);
    assert!(frame3.contains(DELETE_ALL_KITTY_PLACEMENTS));
    assert!(frame3.contains("\x1b_Ga=p,q=2,i=9001,c=10,r=4\x1b\\"));
}

#[test]
fn stack_allocation_and_follow_end() {
    let entries = [
        StackEntry {
            basis: Some(1),
            shrink: Some(0),
            ..StackEntry::default()
        },
        StackEntry {
            basis: Some(0),
            grow: 1,
            ..StackEntry::default()
        },
    ];
    assert_eq!(allocate_stack_sizes(&entries, &[1, 1], Some(4)), [1, 3]);
    assert_eq!(
        stack_lines(vec![lines("top"), lines("body")], &entries, &[], 4),
        ["top", "body", "", ""]
    );

    let shrink_entries = [
        StackEntry {
            shrink: Some(1),
            min_size: 1,
            ..StackEntry::default()
        },
        StackEntry {
            shrink: Some(0),
            ..StackEntry::default()
        },
    ];
    assert_eq!(
        allocate_stack_sizes(&shrink_entries, &[3, 3], Some(4)),
        [1, 3]
    );
    assert_eq!(
        stack_lines(
            vec![lines("a1\na2\na3"), lines("b1\nb2\nb3")],
            &shrink_entries,
            &[],
            4
        ),
        ["a1", "b1", "b2", "b3"]
    );

    let mut content: Vec<String> = (0..100).map(|idx| format!("line {idx}")).collect();
    content.extend(["v1".into(), "v2".into(), "v3".into()]);
    let scroll_entries = [StackEntry {
        basis: Some(0),
        grow: 1,
        ..StackEntry::default()
    }];
    assert_eq!(
        stack_lines(vec![content], &scroll_entries, &[true], 3),
        ["v1", "v2", "v3"]
    );
}

#[test]
fn alt_screen_rewrites_only_changed_rows() {
    let mut screen = AltScreen::new();
    assert!(screen.enter().starts_with("\x1b[?1049h"));
    let first = screen.paint(&lines("a\nb\nc"), 10, 3);
    assert!(first.contains("\x1b[2J"));
    assert!(first.contains("\x1b[1;1H"));
    assert!(first.contains("\x1b[3;1H"));

    let second = screen.paint(&lines("a\nB\nc"), 10, 3);
    assert!(!second.contains("\x1b[2J"));
    assert!(second.contains("\x1b[2;1H\x1b[2KB"));
    assert!(!second.contains("\x1b[1;1H"));
    assert!(!second.contains("\x1b[3;1H"));

    let resized = screen.paint(&lines("a\nB\nc"), 12, 3);
    assert!(resized.contains("\x1b[2J"));

    let exit = screen.exit(&lines("x\ny"), 12);
    assert!(exit.contains("\x1b[?1049l"));
    assert!(exit.contains("x"));
    assert!(exit.ends_with("\x1b[?2026l"));
}

#[test]
fn main_screen_renderer_diffs_and_errors() {
    let mut renderer = Renderer::new();
    let first = renderer
        .render(vec!["one".into(), "two".into()], 10, 5)
        .expect("first frame");
    assert_eq!(renderer.full_redraws, 1);
    assert!(first.contains("one"));
    assert!(first.contains("two"));

    let second = renderer
        .render(vec!["one".into(), "TWO".into()], 10, 5)
        .expect("diff frame");
    assert_eq!(renderer.full_redraws, 1);
    assert!(!second.contains("one"));
    assert!(second.contains("TWO"));

    let err = renderer
        .render(vec!["one".into(), "0123456789X".into()], 10, 5)
        .unwrap_err();
    assert_eq!(
        err,
        LineTooWide {
            line: 1,
            width: 11,
            terminal_width: 10,
        }
    );
}
