//! Comprehensive test suite for `ultron-tui-widgets`: components, autocomplete, editor,
//! vim & vim_editor, select, overlay, scroll_view, viewport, fullscreen, attachments, and image.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use theme::ColorMode;
use tui_ansi::utils::{strip_terminal_sequences, visible_width};
use tui_input::keybindings::{KeybindingsManager, tui_keybindings};
use tui_input::mouse::{MouseButton, MouseEvent, MouseEventType, MouseResult};
use tui_widgets::attachments::*;
use tui_widgets::autocomplete::*;
use tui_widgets::components::*;
use tui_widgets::editor::{Editor, word_wrap_line};
use tui_widgets::fullscreen::*;
use tui_widgets::image::*;
use tui_widgets::overlay::*;
use tui_widgets::scroll_view::*;
use tui_widgets::select::*;
use tui_widgets::viewport::*;
use tui_widgets::vim::*;
use tui_widgets::vim_editor::VimEditor;
use ultron_encoding::base64;

fn make_editor() -> Editor {
    let keys = KeybindingsManager::new(tui_keybindings(), Default::default(), Default::default());
    Editor::new(keys, Box::new(str::to_string), 0)
}

fn make_select_theme() -> SelectListTheme {
    SelectListTheme {
        selected_text: Box::new(|text| format!("[{text}]")),
        description: Box::new(str::to_string),
        scroll_info: Box::new(str::to_string),
        no_match: Box::new(str::to_string),
    }
}

fn make_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; 24];
    buf[0..4].copy_from_slice(&[0x89, 0x50, 0x4e, 0x47]);
    buf[16..20].copy_from_slice(&width.to_be_bytes());
    buf[20..24].copy_from_slice(&height.to_be_bytes());
    buf
}

fn make_gif_bytes(width: u16, height: u16) -> Vec<u8> {
    let mut buf = Vec::with_capacity(10);
    buf.extend_from_slice(b"GIF89a");
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf
}

fn make_jpeg_bytes(width: u16, height: u16) -> Vec<u8> {
    let mut buf = vec![0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08];
    buf.extend_from_slice(&height.to_be_bytes());
    buf.extend_from_slice(&width.to_be_bytes());
    buf.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]);
    buf
}

fn make_webp_vp8x_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; 30];
    buf[0..4].copy_from_slice(b"RIFF");
    buf[8..12].copy_from_slice(b"WEBP");
    buf[12..16].copy_from_slice(b"VP8X");
    let w_minus = width - 1;
    let h_minus = height - 1;
    buf[24] = (w_minus & 0xff) as u8;
    buf[25] = ((w_minus >> 8) & 0xff) as u8;
    buf[26] = ((w_minus >> 16) & 0xff) as u8;
    buf[27] = (h_minus & 0xff) as u8;
    buf[28] = ((h_minus >> 8) & 0xff) as u8;
    buf[29] = ((h_minus >> 16) & 0xff) as u8;
    buf
}

fn make_webp_vp8l_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; 30];
    buf[0..4].copy_from_slice(b"RIFF");
    buf[8..12].copy_from_slice(b"WEBP");
    buf[12..16].copy_from_slice(b"VP8L");
    let bits = (width - 1) | ((height - 1) << 14);
    buf[21..25].copy_from_slice(&bits.to_le_bytes());
    buf
}

#[test]
fn basic_components_render() {
    let mut text = Text::new("hello world", 1, 1, None);
    let lines = text.render(10);
    assert_eq!(lines.len(), 4);
    assert!(lines.iter().all(|line| visible_width(line) == 10));

    text.release_cache();
    text.set_text("   \t  ");
    assert!(text.render(10).is_empty());

    let mut trunc = TruncatedText {
        text: "first line is very long\nsecond line".into(),
        padding_x: 1,
        padding_y: 0,
    };
    let trunc_lines = trunc.render(12);
    assert_eq!(trunc_lines.len(), 1);
    assert!(trunc_lines[0].contains("..."));

    let mut panel = Panel {
        children: vec![Box::new(Text::new("hi", 0, 0, None))],
        padding_x: 2,
        padding_y: 1,
        bg: None,
    };
    let panel_lines = panel.render(10);
    assert_eq!(panel_lines.len(), 3);
    assert!(panel_lines[1].starts_with("  hi"));

    let mut container = Container {
        children: vec![
            Box::new(Spacer(2)),
            Box::new(Text::new("end", 0, 0, None)),
        ],
    };
    let out = container.render(8);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0], "");
    assert_eq!(out[2].trim(), "end");
}

#[test]
fn overlay_layout_compositing_and_split() {
    let opts = OverlayOptions {
        width: Some(SizeValue::Percent(50.0)),
        max_height: Some(SizeValue::Abs(10)),
        anchor: Anchor::Center,
        margin: [1, 2, 1, 2],
        ..Default::default()
    };
    let layout = resolve_overlay_layout(&opts, 6, 80, 24);
    assert_eq!(layout.width, 40);
    assert_eq!(layout.max_height, Some(10));
    assert_eq!(layout.col, 20);
    assert_eq!(layout.row, 9);

    let base = "0123456789";
    let merged = composite_line(base, "ABCD", 3, 4, 10);
    assert_eq!(strip_terminal_sequences(&merged), "012ABCD789");

    assert_eq!(split_widths(80, false, 30), (80, 0));
    assert_eq!(split_widths(80, true, 30), (49, 30));

    let split = render_split(&["left".into()], &["right".into()], 6, 6, "│");
    assert_eq!(split.len(), 1);
    assert_eq!(strip_terminal_sequences(&split[0]), "left  │right ");
}

#[test]
fn scroll_view_behavior() {
    let mut view = ScrollView::new(true, Scrollbar::Auto);
    view.update_layout(50, 10);
    assert_eq!(view.scroll_top(), 40);
    assert!(view.is_following_end());

    let rem = view.scroll_by(-15);
    assert_eq!(rem, 0);
    assert_eq!(view.scroll_top(), 25);
    assert!(!view.is_following_end());
    assert!(view.is_scrollbar_visible());

    let deadline = view.deadline().expect("auto scrollbar schedules hide deadline");
    assert!(view.poll(deadline + Duration::from_millis(1)));
    assert!(!view.is_scrollbar_visible());

    view.scroll_to_end();
    assert_eq!(view.scroll_top(), 40);
    assert!(view.is_following_end());

    let rect = Rect {
        x: 0,
        y: 0,
        width: 10,
        height: 5,
    };
    view.update_layout(20, 5);
    view.set_scrollbar_active(true);
    let geom = scrollbar_geometry(&view, rect, 20, false).expect("scrollbar visible");
    assert_eq!(geom.column, 9);
    assert_eq!(geom.track_height, 5);

    let mut screen = vec!["abcdefghij".to_string(); 5];
    paint_scrollbar(&view, rect, 20, &mut screen, 10);
    assert_eq!(visible_width(&screen[0]), 10);
    assert_eq!(grapheme_cell_range("a界b", 1), Some((1, 3)));
}

#[test]
fn select_list_settings_list_and_loader() {
    let items = vec![
        SelectItem {
            value: "help".into(),
            label: "help".into(),
            description: Some("Show help".into()),
        },
        SelectItem {
            value: "quit".into(),
            label: "quit".into(),
            description: Some("Exit app".into()),
        },
    ];
    let mut list = SelectList::new(items, 5, make_select_theme());
    assert_eq!(list.selected_item().map(|item| item.value.as_str()), Some("help"));

    let evt = list.handle_input("\x1b[B");
    assert!(matches!(evt, Some(SelectEvent::SelectionChanged(ref item)) if item.value == "quit"));

    let confirmed = list.handle_input("\r");
    assert!(matches!(confirmed, Some(SelectEvent::Selected(ref item)) if item.value == "quit"));

    let mut events = Vec::new();
    let click = MouseEvent {
        kind: MouseEventType::Click,
        button: MouseButton::Left,
        x: 1,
        y: 0,
        screen_x: 1,
        screen_y: 0,
        width: 40,
        height: 5,
        shift: false,
        alt: false,
        ctrl: false,
        wheel_delta: None,
        click_count: Some(1),
    };
    list.handle_mouse(&click, &mut events);
    assert!(events.iter().any(|ev| matches!(ev, SelectEvent::Selected(item) if item.value == "help")));

    let mut settings = SettingsList::new(
        vec![SettingItem {
            id: "theme".into(),
            label: "Theme".into(),
            description: Some("Color scheme".into()),
            current_value: "dark".into(),
            values: vec!["dark".into(), "light".into()],
        }],
        5,
        SettingsListTheme {
            label: Box::new(|text, _| text.to_string()),
            value: Box::new(|text, _| text.to_string()),
            description: Box::new(str::to_string),
            cursor: "> ".into(),
            hint: Box::new(str::to_string),
        },
    );
    assert_eq!(
        settings.handle_input(" "),
        Some(SettingsEvent::Changed {
            id: "theme".into(),
            value: "light".into(),
        })
    );
    assert!(!settings.render(40).is_empty());

    let mut loader = Loader::new(Box::new(str::to_string), Box::new(str::to_string), "Working", None);
    assert!(loader.is_animated());
    let first = loader.render(30);
    loader.tick();
    let second = loader.render(30);
    assert_ne!(first, second);
    assert!(loader.handle_input("\x1b"));
    assert!(loader.aborted());
}

#[test]
fn editor_core_operations() {
    let mut editor = make_editor();
    editor.handle_input("h");
    editor.handle_input("i");
    editor.handle_input(" ");
    editor.handle_input("world");
    assert_eq!(editor.text(), "hi world");

    editor.handle_input("\x17");
    assert_eq!(editor.text(), "hi ");
    editor.handle_input("\x19");
    assert_eq!(editor.text(), "hi world");

    editor.undo_edit();
    assert_eq!(editor.text(), "hi ");

    let long_paste = (0..12).map(|idx| format!("line {idx}")).collect::<Vec<_>>().join("\n");
    editor.handle_input(&format!("{PASTE_START}{long_paste}{PASTE_END}"));
    assert!(editor.text().contains("[paste #1 +12 lines]"));
    assert!(editor.expanded_text().contains("line 11"));

    let wrapped = word_wrap_line("hello world again", 10);
    assert!(wrapped.len() >= 2);
    assert_eq!(wrapped[0].text, "hello ");

    let rendered = editor.render(30);
    assert!(rendered.len() >= 3);
}

struct AsyncStub;

impl Autocomplete for AsyncStub {
    fn get_suggestions(
        &self,
        _lines: &[String],
        _line: usize,
        _col: usize,
        _force: bool,
    ) -> Option<AutocompleteSuggestions> {
        Some(AutocompleteSuggestions {
            items: vec![AutocompleteItem::new("@src/main.rs")],
            prefix: "@sr".into(),
        })
    }

    fn suggestions_job(
        &self,
        _lines: &[String],
        _line: usize,
        _col: usize,
        _force: bool,
    ) -> SuggestionsJob {
        SuggestionsJob::Background(Box::new(|_| {
            Some(AutocompleteSuggestions {
                items: vec![AutocompleteItem::new("@src/main.rs")],
                prefix: "@sr".into(),
            })
        }))
    }
}

#[test]
fn autocomplete_and_picker() {
    let source = CombinedAutocomplete::new(
        vec![SlashCommand {
            name: "model".into(),
            description: Some("Switch model".into()),
            argument_hint: Some("<name>".into()),
            argument_completions: Some(Box::new(|arg| {
                let items = vec![AutocompleteItem::new("claude"), AutocompleteItem::new("gemini")];
                Some(
                    items
                        .into_iter()
                        .filter(|item| item.value.starts_with(arg))
                        .collect(),
                )
            })),
        }],
        ".",
        None,
    );

    let suggestions = source
        .get_suggestions(&["/mo".into()], 0, 3, false)
        .expect("slash match");
    assert_eq!(suggestions.items[0].value, "model");

    let completed = apply_completion(&["/mo".into()], 0, 3, &suggestions.items[0], "/mo");
    assert_eq!(completed.lines[0], "/model ");
    assert_eq!(completed.cursor_col, 7);

    let arg_sugg = source
        .get_suggestions(&["/model ge".into()], 0, 9, false)
        .expect("arg match");
    assert_eq!(arg_sugg.items[0].value, "gemini");

    let mut editor = make_editor();
    editor.set_autocomplete(Box::new(AsyncStub));
    for ch in ["@","s","r"] {
        editor.handle_input(ch);
    }
    assert!(editor.has_pending_autocomplete());
    editor.fire_autocomplete_debounce();
    assert!(editor.wait_autocomplete(Duration::from_secs(2)));
    assert!(editor.is_showing_autocomplete());

    editor.handle_input("\t");
    assert_eq!(editor.text(), "@src/main.rs ");
}

#[test]
fn vim_state_and_vim_editor_operations() {
    let mut vim_state = VimState::new();
    let lines = vec!["hello (world) foo".to_string()];
    let buf = VimBuffer {
        lines: &lines,
        cursor_line: 0,
        cursor_col: 7,
    };
    let _ = vim_state.handle_key("d", &buf);
    let _ = vim_state.handle_key("i", &buf);
    let cmds = vim_state.handle_key("(", &buf).expect("di(");
    assert!(!cmds.is_empty());

    let mut editor = make_editor();
    editor.set_text("alpha beta gamma");
    let mut vim = VimEditor::new();
    let yanked = Arc::new(Mutex::new(String::new()));
    let yanked_clone = Arc::clone(&yanked);
    vim.on_yank = Some(Box::new(move |text| {
        *yanked_clone.lock().expect("lock") = text.to_string();
    }));

    assert!(vim.handle_input(&mut editor, "\x1b"));
    assert_eq!(vim.mode(), VimMode::Normal);

    vim.handle_input(&mut editor, "0");
    vim.handle_input(&mut editor, "y");
    vim.handle_input(&mut editor, "i");
    vim.handle_input(&mut editor, "w");
    assert_eq!(yanked.lock().expect("lock").as_str(), "alpha");

    vim.handle_input(&mut editor, "w");
    vim.handle_input(&mut editor, "d");
    vim.handle_input(&mut editor, "a");
    vim.handle_input(&mut editor, "w");
    assert_eq!(editor.text(), "alpha gamma");

    vim.handle_input(&mut editor, "u");
    assert_eq!(editor.text(), "alpha beta gamma");

    vim.handle_input(&mut editor, "v");
    vim.handle_input(&mut editor, "e");
    assert!(vim.selection(&editor).is_some());
    assert_eq!(vim.indicator(&editor).selected_lines, 1);

    let _ = pos(0, 0);
}

#[test]
fn viewport_diff_and_gate() {
    let mut renderer = ViewportRenderer::new();
    let frame1 = renderer.render(
        &FramePlan {
            history: Some(HistoryBatch {
                id: 1,
                rows: vec!["hist 1".into()],
                kind: HistoryKind::Append,
            }),
            viewport: vec!["row 1".into(), "row 2".into()],
        },
        40,
        10,
    );
    assert_eq!(frame1.acknowledged, Some(1));
    assert_eq!(renderer.history_rows_written, 1);
    assert_eq!(renderer.rows_written, 2);

    let frame2 = renderer.render(
        &FramePlan {
            history: None,
            viewport: vec!["row 1".into(), "row 2 updated".into()],
        },
        40,
        10,
    );
    assert_eq!(frame2.acknowledged, None);
    assert_eq!(renderer.rows_written, 3);

    let mut gate = RenderGate::new();
    let now = Instant::now();
    assert_eq!(gate.poll(now, None), GateDecision::Idle);
    gate.request();
    assert_eq!(gate.poll(now, Some(gate.max_pending + 1)), GateDecision::Wait(gate.backlog_retry));
    assert_eq!(gate.skipped, 1);
    assert_eq!(gate.poll(now, Some(0)), GateDecision::Render);
    gate.rendered(Duration::from_millis(5));
    gate.request();
    assert!(matches!(gate.poll(now + Duration::from_millis(5), Some(0)), GateDecision::Wait(_)));
    assert_eq!(gate.poll(now + Duration::from_millis(40), Some(0)), GateDecision::Render);
}

struct StubTarget {
    clicked: bool,
}

impl MouseTargets for StubTarget {
    fn dispatch_at(&mut self, event: &MouseEvent) -> Option<MouseDispatch> {
        if event.screen_y != 0 || event.screen_x != 0 {
            return None;
        }
        if event.kind == MouseEventType::Click {
            self.clicked = true;
        }
        let target = MouseTarget {
            id: 1,
            origin_x: 0,
            origin_y: 0,
            width: 10,
            height: 1,
        };
        Some(MouseDispatch {
            result: MouseResult {
                handled: Some(true),
                ..MouseResult::default()
            },
            target,
        })
    }

    fn dispatch_to(&mut self, target: &MouseTarget, event: &MouseEvent) -> Option<MouseDispatch> {
        if event.kind == MouseEventType::Click {
            self.clicked = true;
        }
        Some(MouseDispatch {
            result: MouseResult {
                handled: Some(true),
                ..MouseResult::default()
            },
            target: *target,
        })
    }
}

#[test]
fn fullscreen_viewport_interactions() {
    assert_eq!(mouse_tracking(&|_| None), ENABLE_ALL_MOTION_MOUSE);
    assert_eq!(
        mouse_tracking(&|key| (key == "TMUX").then(|| "1".into())),
        ENABLE_BUTTON_MOTION_MOUSE
    );
    assert_eq!(
        LinkHover::On.mouse_tracking(&|key| (key == "TMUX").then(|| "1".into())),
        (ENABLE_ALL_MOTION_MOUSE, true)
    );
    assert!(is_focus_report("\x1b[I"));
    assert!(is_right_click_press(2, false));
    assert!(right_click_paste_enabled("win32", &|_| None));
    assert!(!right_click_paste_enabled("linux", &|_| None));

    assert!(openable_url("https://example.com/a"));
    assert!(openable_url("mailto:a@b.com"));
    assert!(!openable_url("file:///etc/passwd"));
    assert_eq!(
        osc8_link_at_column("a \x1b]8;;https://x.dev\x1b\\link\x1b]8;;\x1b\\ b", 3).as_deref(),
        Some("https://x.dev")
    );
    assert_eq!(
        plain_url_at_column("(see https://x.dev/a_(b)).", 10).as_deref(),
        Some("https://x.dev/a_(b)")
    );
    assert_eq!(word_selection("open src/main-file.rs now", 9), Some((5, 18)));

    let mut vp = FullscreenViewport::default();
    vp.link_hover = true;
    let opened = Arc::new(Mutex::new(Vec::new()));
    let opened_clone = Arc::clone(&opened);
    vp.open_url = Some(Arc::new(move |url| {
        opened_clone.lock().expect("lock").push(url.to_string());
    }));

    let content = vec![
        "visit \x1b]8;;https://rust-lang.org\x1b\\rust\x1b]8;;\x1b\\".to_string(),
        "second line".to_string(),
        "third line".to_string(),
    ];
    let rect = Rect {
        x: 0,
        y: 0,
        width: 40,
        height: 3,
    };
    let rows = vp.layout(content, rect);
    let _ = vp.finish_frame(rows, 40, 3);

    let keys = KeybindingsManager::new(tui_keybindings(), Default::default(), Default::default());
    let now = Instant::now();
    let _ = vp.handle_input("\x1b[<0;8;1M", &keys, now);
    let _ = vp.handle_input("\x1b[<0;8;1m", &keys, now);
    assert_eq!(opened.lock().expect("lock").as_slice(), &["https://rust-lang.org"]);

    let _ = vp.handle_input("\x1b[<0;1;2M", &keys, now);
    let _ = vp.handle_input("\x1b[<32;6;2M", &keys, now);
    let res = vp.handle_input("\x1b[<0;6;2m", &keys, now);
    assert_eq!(res, ViewportInput::Copy("second".into()));

    vp.copied(Ok(()), now);
    assert!(vp.deadline().is_some());

    let mut target = StubTarget { clicked: false };
    let _ = vp.handle_input_with("\x1b[<0;1;1M", &keys, now, &mut target);
    let _ = vp.handle_input_with("\x1b[<0;1;1m", &keys, now, &mut target);
    assert!(target.clicked);
}

#[test]
fn attachments_and_paste() {
    let mut bp = BracketedPaste::new();
    assert_eq!(bp.process("plain"), PasteResult::NotHandled);
    assert_eq!(
        bp.process(&format!("{PASTE_START}hello ")),
        PasteResult::Handled {
            content: None,
            remaining: String::new(),
        }
    );
    assert_eq!(
        bp.process(&format!("world{PASTE_END}!")),
        PasteResult::Handled {
            content: Some("hello world".into()),
            remaining: "!".into(),
        }
    );

    assert_eq!(decode_reencoded_paste_controls("a\x1b[106;5ub"), "a\nb");
    assert_eq!(
        extract_paste_paths_from_text("'/tmp/my img.png' /tmp/b.jpg"),
        Some(vec!["/tmp/my img.png".into(), "/tmp/b.jpg".into()])
    );
    assert_eq!(
        extract_image_paste_paths_from_text("/tmp/screen shot.png"),
        Some(vec!["/tmp/screen shot.png".into()])
    );
    assert_eq!(
        classify_paste("/tmp/a.png"),
        PasteAction::Attach(vec!["/tmp/a.png".into()])
    );

    let mut enhanced = EnhancedPaste::new();
    let _ = enhanced.handle_input("\x1b]5522;type=read:status=OK\x07");
    let mime_b64 = base64::encode(b"text/plain");
    let _ = enhanced.handle_input(&format!("\x1b]5522;type=read:status=DATA:mime={mime_b64}\x07"));
    let req = enhanced
        .handle_input("\x1b]5522;type=read:status=DONE\x07")
        .expect("osc5522");
    assert!(matches!(req.as_slice(), [PasteEvent::Write(_)]));

    let payload = base64::encode(b"pasted text");
    let _ = enhanced.handle_input(&format!(
        "\x1b]5522;type=read:status=DATA:mime={mime_b64};{payload}\x07"
    ));
    let done = enhanced
        .handle_input("\x1b]5522;type=read:status=DONE\x07")
        .expect("done");
    assert_eq!(done, vec![PasteEvent::Text("pasted text".into())]);

    let mut attachments = Attachments::default();
    let png_b64 = base64::encode(make_png_bytes(640, 480));
    let placeholder = attachments.add_image(png_b64, "image/png", Some("/tmp/a.png".into()));
    assert_eq!(placeholder, "[Image #1, 640x480]");
    assert_eq!(placeholder_spans(&format!("look {placeholder}")), vec![(5, 24)]);

    let pastes = vec![(1u64, "line1\nline2".to_string())];
    let chips = draft_chips(&format!("{placeholder} [paste #1 +2 lines]"), &pastes, &attachments);
    assert_eq!(chips.len(), 2);
    let band = chip_band(&chips, 40);
    assert_eq!(band.len(), 6);

    let mut recall = DraftRecall::default();
    recall.remember("draft", &attachments);
    assert!(recall.has_draft());
    assert!(recall.recall("nonempty").is_none());
    assert_eq!(recall.recall("").map(|(text, _)| text), Some("draft".into()));
}

#[test]
fn image_protocols_and_sizing() {
    let png_b64 = base64::encode(make_png_bytes(320, 200));
    assert_eq!(
        image_dimensions(&png_b64, "image/png"),
        Some(Dimensions {
            width_px: 320,
            height_px: 200,
        })
    );

    let gif_b64 = base64::encode(make_gif_bytes(120, 90));
    assert_eq!(
        image_dimensions(&gif_b64, "image/gif"),
        Some(Dimensions {
            width_px: 120,
            height_px: 90,
        })
    );

    let jpg_b64 = base64::encode(make_jpeg_bytes(640, 480));
    assert_eq!(
        image_dimensions(&jpg_b64, "image/jpeg"),
        Some(Dimensions {
            width_px: 640,
            height_px: 480,
        })
    );

    let vp8x_b64 = base64::encode(make_webp_vp8x_bytes(800, 600));
    assert_eq!(
        image_dimensions(&vp8x_b64, "image/webp"),
        Some(Dimensions {
            width_px: 800,
            height_px: 600,
        })
    );

    let vp8l_b64 = base64::encode(make_webp_vp8l_bytes(1024, 768));
    assert_eq!(
        image_dimensions(&vp8l_b64, "image/webp"),
        Some(Dimensions {
            width_px: 1024,
            height_px: 768,
        })
    );

    let caps = detect_capabilities(&|key| (key == "KITTY_WINDOW_ID").then(|| "1".into()), false, false);
    assert_eq!(caps.images, Some(ImageProtocol::Kitty));
    assert_eq!(color_mode(&caps), ColorMode::Truecolor);

    let overridden = capabilities(
        &|_| None,
        false,
        false,
        &CapabilityOverrides {
            images: Some(Some(ImageProtocol::Iterm2)),
            true_color: Some(false),
            hyperlinks: Some(true),
        },
    );
    assert_eq!(overridden.images, Some(ImageProtocol::Iterm2));
    assert_eq!(color_mode(&overridden), ColorMode::Ansi256);

    let probed = probed_capabilities(
        &|key| (key == "TMUX").then(|| "/tmp/tmux".into()),
        &CapabilityOverrides::default(),
        &|| true,
    );
    assert!(probed.hyperlinks);
    assert!(termfeatures_list_hyperlinks("RGB,hyperlinks,sixel"));

    let (cols, rows) = calculate_image_cell_size(
        Dimensions {
            width_px: 900,
            height_px: 900,
        },
        40,
        Some(20),
        DEFAULT_CELL,
    );
    assert!(cols <= 40 && rows <= 20);

    let id = allocate_image_id();
    assert!(id >= 1);
    let rendered = render_image(
        &png_b64,
        Dimensions {
            width_px: 320,
            height_px: 200,
        },
        &caps,
        DEFAULT_CELL,
        RenderOptions {
            max_width: Some(20),
            max_height: Some(10),
            image_id: Some(id),
            move_cursor: false,
        },
    )
    .expect("kitty render");
    assert!(rendered.sequence.starts_with("\x1b_G"));
    assert!(kitty_image_metadata(&rendered.sequence).is_some());
    assert!(kitty_image_placement(&rendered.sequence).is_some());

    let cropped = crop_kitty_image_line(&rendered.sequence, 1, 2);
    assert!(cropped.contains("y="));
    assert!(cropped.contains("r=2"));

    let chunked = encode_kitty(&"A".repeat(5000), Some(10), Some(5), Some(7), false);
    assert!(chunked.contains("m=1;"));
    assert!(chunked.contains("m=0;"));

    let iterm = encode_iterm2("AAAA", Some("10"), Some("auto"), Some("pic.png"), true, true);
    assert!(iterm.starts_with("\x1b]1337;File="));

    assert!(hyperlink("site", "https://example.com").contains("\x1b]8;;https://example.com\x1b\\"));
    assert_eq!(hyperlink("bad", "https://a\x07b"), "bad");

    let fallback = image_fallback(
        "image/png",
        Some(Dimensions {
            width_px: 100,
            height_px: 50,
        }),
        Some("/home/user/pic.png"),
        false,
        Some("/home/user"),
    );
    assert_eq!(fallback, "[Image: ~/pic.png [image/png] 100x50]");

    let no_img_caps = Capabilities {
        images: None,
        true_color: false,
        hyperlinks: false,
    };
    let mut img = Image::new(&png_b64, "image/png", Box::new(str::to_string), no_img_caps);
    let lines = img.render(60);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("320x200"));
}
