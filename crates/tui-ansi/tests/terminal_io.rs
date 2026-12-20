use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use tui_ansi::*;

type Rgb = (u8, u8, u8);

const HANG_GUARD: Duration = Duration::from_secs(5);

#[test]
fn osc11_reply_parsing_literals() {
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgb:fafa/fafa/fafa\x07"),
        Some((250, 250, 250))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgb:1e/1e/2e\x1b\\"),
        Some((30, 30, 46))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgb:8/0/f\x07"),
        Some((136, 0, 255))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgb:800/000/fff\x07"),
        Some((128, 0, 255))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;#102030\x07"),
        Some((16, 32, 48))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;#101020203030\x07"),
        Some((16, 32, 48))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgba:ff/00/80/ff\x07"),
        Some((255, 0, 128))
    );
    assert_eq!(
        parse_osc11_background_color("\x1b]11;rgb:zz/00/00\x07"),
        None
    );
    assert!(is_osc11_background_color_response("\x1b]11;garbage\x07"));
    assert!(!is_osc11_background_color_response("\x1b]11;rgb:ff/ff/ff"));
}

fn feed_osc11(reads: &[&str], expecting: bool) -> (Vec<Option<Rgb>>, Vec<String>) {
    let mut buffer = StdinBuffer::new();
    let mut reader = Osc11Reader::new();
    let mut replies = Vec::new();
    let mut forward = Vec::new();
    for chunk in reads {
        let mut seqs: Vec<String> = buffer
            .process(chunk)
            .into_iter()
            .map(|event| match event {
                StdinEvent::Data(seq) => seq,
                StdinEvent::Paste(body) => panic!("unexpected paste: {body:?}"),
            })
            .collect();
        seqs.extend(buffer.flush());
        for seq in seqs {
            let Osc11Read { reply, forward: out } = reader.input(&seq, expecting);
            replies.extend(reply);
            forward.extend(out);
        }
    }
    assert_eq!(reader.held(), "");
    (replies, forward)
}

#[test]
fn osc11_reader_whole_and_split_replies() {
    let (replies, forward) = feed_osc11(&["ab\x1b]11;rgb:ffff/ffff/ffff\x07cd"], true);
    assert_eq!(replies, [Some((255, 255, 255))]);
    assert_eq!(forward, ["a", "b", "c", "d"]);

    let (replies, forward) = feed_osc11(&["\x1b]11;rgb:fa", "fa/fafa/fafa\x07"], true);
    assert_eq!(replies, [Some((250, 250, 250))]);
    assert!(forward.is_empty());

    let (replies, forward) = feed_osc11(&["\x1b]11;rgb:1e/1e", "/2e\x07q"], true);
    assert_eq!(replies, [Some((30, 30, 46))]);
    assert_eq!(forward, ["q"]);

    let (replies, forward) = feed_osc11(&["\x1b]11;rgb:ff", "\x7f"], true);
    assert!(replies.is_empty());
    assert_eq!(forward, ["\x7f"]);

    let (replies, forward) = feed_osc11(&["\x1b]", "x"], true);
    assert!(replies.is_empty());
    assert_eq!(forward, ["\x1b]", "x"]);
}

#[test]
fn keyboard_protocol_flow() {
    assert_eq!(
        parse_negotiation_sequence("\x1b[?7u"),
        Some(NegotiationSequence::KittyFlags(7))
    );
    assert_eq!(
        parse_negotiation_sequence("\x1b[?62;4c"),
        Some(NegotiationSequence::DeviceAttributes)
    );

    let now = Instant::now();
    let mut proto = KeyboardProtocol::new();
    assert_eq!(proto.query(), KITTY_KEYBOARD_PROTOCOL_QUERY);

    // Split Kitty reply reassembles and activates protocol.
    let part1 = proto.input("\x1b[?", now);
    assert!(part1.forward.is_empty());
    assert!(proto.flush_deadline().is_some());
    let part2 = proto.input("7u", now);
    assert!(part2.kitty_activated);
    assert!(proto.kitty_active());
    assert_eq!(proto.stop(), KITTY_KEYBOARD_PROTOCOL_POP);

    // DA sentinel without Kitty flags enables modifyOtherKeys fallback.
    let mut fallback = KeyboardProtocol::new();
    fallback.query();
    let da = fallback.input("\x1b[?1;2c", now);
    assert_eq!(da.write, MODIFY_OTHER_KEYS_ENABLE);
    assert!(fallback.modify_other_keys_active());
    assert_eq!(
        fallback.stop(),
        format!("{KITTY_KEYBOARD_PROTOCOL_POP}{MODIFY_OTHER_KEYS_DISABLE}")
    );

    let mut stalled = KeyboardProtocol::new();
    stalled.input("\x1b[?9", now);
    assert_eq!(stalled.poll(now), None);
    assert_eq!(
        stalled.poll(now + RESPONSE_FRAGMENT_TIMEOUT),
        Some("\x1b[?9".to_string())
    );
}

#[test]
fn stdin_buffer_escape_paste_and_pump() {
    let mut buf = StdinBuffer::new().with_escape_timeout(Duration::from_millis(100));
    assert!(buf.process("\x1b").is_empty());
    assert_eq!(buf.flush_after(), Some(Duration::from_millis(100)));
    assert_eq!(buf.flush(), vec!["\x1b"]);

    assert_eq!(
        buf.process("x\x1b[200~hello\x1b[201~y"),
        vec![
            StdinEvent::Data("x".into()),
            StdinEvent::Paste("hello".into()),
            StdinEvent::Data("y".into()),
        ]
    );
    assert_eq!(buf.process_bytes(&[225]), vec![StdinEvent::Data("\x1ba".into())]);

    let rx = spawn_input_pump(io::Cursor::new(b"ab\x1b[200~cd\x1b[201~".to_vec()));
    let collected: Vec<String> = rx.iter().collect();
    assert_eq!(collected, vec!["a", "b", "\x1b[200~cd\x1b[201~"]);
}

#[test]
fn terminal_timeout_and_io() {
    assert_eq!(resolve_escape_timeout(&|_| None), Duration::from_millis(10));
    assert_eq!(
        resolve_escape_timeout(&|key| (key == "SSH_TTY").then(|| "/dev/pts/0".into())),
        Duration::from_millis(100)
    );
    assert_eq!(
        resolve_escape_timeout(&|key| (key == "PI_TUI_ESC_TIMEOUT").then(|| "45".into())),
        Duration::from_millis(45)
    );

    let mut term = Terminal::new(Vec::<u8>::new());
    term.start(false).expect("start");
    term.start_keyboard_protocol().expect("keyboard query");
    term.hide_cursor().expect("hide");
    term.show_cursor().expect("show");
    term.stop().expect("stop");
    let written = String::from_utf8(term.out).expect("utf8");
    assert!(written.starts_with("\x1b[?2004h"));
    assert!(written.contains(KITTY_KEYBOARD_PROTOCOL_QUERY));
    assert!(written.contains("\x1b[?2004l"));
    assert!(written.contains(KITTY_KEYBOARD_PROTOCOL_POP));
}

#[test]
fn render_debug_formatting_and_dump_json() {
    let at = LocalStamp {
        year: 2026,
        month: 3,
        day: 7,
        hour: 9,
        minute: 5,
        second: 2,
    };
    assert_eq!(
        write_log_path("/logs", true, at, 4242),
        Some(Path::new("/logs/tui-2026-03-07_09-05-02-4242.log").to_path_buf())
    );
    assert_eq!(
        write_log_path("/logs/out.log", false, at, 1),
        Some(Path::new("/logs/out.log").to_path_buf())
    );
    assert_eq!(write_log_path("", true, at, 1), None);
    assert_eq!(render_dump_name(17, 123_456_789), "render-17-21i3v9.log");
    assert_eq!(redraw_line("2026-01-01T00:00:00.000Z", "ok"), "[2026-01-01T00:00:00.000Z] ok\n");

    let dump = RenderDump {
        first_changed: 1,
        viewport_top: 0,
        cursor_row: 2,
        height: 24,
        line_diff: 0,
        hardware_cursor_row: 2,
        render_end: 2,
        final_cursor_row: 2,
        cursor_pos: Some((2, 4)),
        new_lines: vec!["a".into(), "b".into()],
        previous_lines: vec!["a".into()],
        written: 12,
    };
    let rendered = dump.text();
    assert!(rendered.contains("cursorPos: {\"row\":2,\"col\":4}"));
    assert!(rendered.contains("=== newLines ===\n[\n  \"a\",\n  \"b\"\n]"));
    assert!(rendered.contains("[12 chars written in bounded chunks]"));

    let none = RenderDebug::from_env(
        &|_| None,
        None,
        Path::new("/tmp"),
        Path::new("/tmp"),
        Box::new(|| 0),
    );
    assert!(none.is_none());
}

#[derive(Clone)]
struct GatedSink {
    open: Arc<(Mutex<bool>, Condvar)>,
    out: Arc<Mutex<Vec<u8>>>,
    per_write: usize,
}

impl GatedSink {
    fn new(open: bool, per_write: usize) -> Self {
        Self {
            open: Arc::new((Mutex::new(open), Condvar::new())),
            out: Arc::new(Mutex::new(Vec::new())),
            per_write,
        }
    }

    fn set(&self, open: bool) {
        *self.open.0.lock().unwrap() = open;
        self.open.1.notify_all();
    }

    fn bytes(&self) -> Vec<u8> {
        self.out.lock().unwrap().clone()
    }
}

impl Write for GatedSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut open = self.open.0.lock().unwrap();
        while !*open {
            open = self.open.1.wait(open).unwrap();
        }
        let count = buf.len().min(self.per_write);
        self.out.lock().unwrap().extend_from_slice(&buf[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn tty_writer_chunking_and_retry() {
    let frame = vec![b'x'; MAX_TTY_WRITE_CHUNK_BYTES * 2 + 7];
    let mut requested = Vec::new();
    let mut output = Vec::new();
    write_all_chunked(
        |chunk| {
            requested.push(chunk.len());
            output.extend_from_slice(chunk);
            Ok(chunk.len())
        },
        &frame,
        |_| {},
    )
    .expect("chunked write");
    assert_eq!(requested, [16384, 16384, 7]);
    assert_eq!(output, frame);

    let mut calls = 0;
    let mut retried = Vec::new();
    write_all_chunked(
        |chunk| {
            calls += 1;
            match calls {
                1 => Err(ErrorKind::Interrupted.into()),
                2 => Err(ErrorKind::WouldBlock.into()),
                _ => {
                    retried.extend_from_slice(chunk);
                    Ok(chunk.len())
                }
            }
        },
        b"hi",
        |_| {},
    )
    .expect("retry");
    assert_eq!(retried, b"hi");
    let err = write_all_chunked(|_| Ok(0), b"x", |_| {}).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::WriteZero);
}

#[test]
fn tty_writer_async_lifecycle() {
    let sink = GatedSink::new(true, usize::MAX);
    let handle = TtyHandle::new(TtyWriter::new(sink.clone()).expect("writer"));
    let second = handle.clone();
    handle.write("hello ");
    second.write("world");
    assert!(handle.flush_sync(HANG_GUARD));
    assert_eq!(sink.bytes(), b"hello world");
    assert_eq!(handle.pending(), 0);
    assert!(!handle.dead());

    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut broken = TtyWriter::new(Broken).expect("broken writer");
    broken.write("doomed");
    assert!(broken.flush_sync(HANG_GUARD));
    assert!(broken.dead());
    assert_eq!(broken.write("more"), 0);
    broken.stop(Duration::from_millis(50));

    let blocked_sink = GatedSink::new(false, usize::MAX);
    let mut blocked = TtyWriter::new(blocked_sink.clone()).expect("blocked writer");
    blocked.write("stuck");
    let (done_tx, done_rx) = mpsc::channel();
    std::thread::spawn(move || {
        blocked.stop(Duration::from_millis(30));
        let _ = done_tx.send(());
    });
    let returned = done_rx.recv_timeout(HANG_GUARD).is_ok();
    blocked_sink.set(true);
    assert!(returned);
}

#[test]
fn proc_run_executes_helper_on_path() {
    let path = std::env::var("PATH").ok();
    let out = proc::run("echo", path.as_deref(), &["hello"], None, Some(HANG_GUARD));
    assert_eq!(out, Some(b"hello\n".to_vec()));
    assert_eq!(proc::run("echo", None, &["hello"], None, None), None);
}
