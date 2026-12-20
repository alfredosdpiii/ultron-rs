//! `ultron watch` (watch.ts): the RLM view of a running `ultron mcp` session (Claude Code's TUI cannot draw it). It
//! polls the server's control socket for the read-only inspections the native TUI polls (`agents.status {graph:
//! true}`, `instances.list`, `rlm.pool`, `ctx.state`, `rlm.frames`) plus the root cells Claude Code ran, and draws
//! them with the TUI's RLM views: a header, the docked RLM panel, then the RLM pane. `--once` prints one frame.

use crate::json_ext::JsonExt;
use claude_root::control::{ControlClient, ServerQuery, control_dir, find_server, list_servers};
use rlm_views::pane::RlmPane;
use rlm_views::poller::{RlmPoller, WATCH_FRAME_LIMIT};
use rlm_views::visualizer::RlmSnapshot;
use rlm_views::visualizer::{RlmClock, RlmStyle, RlmTurn, parse_cell};
use ultron_json::{JsonMap as Map, JsonValue as Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use theme::Fg;

const POLL: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WatchArgs {
    pub socket: Option<String>,
    pub list: bool,
    pub once: bool,
    pub plain: bool,
    pub width: Option<u64>,
}

pub fn parse_watch_args(args: &[String]) -> Result<WatchArgs, String> {
    let mut parsed = WatchArgs::default();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--socket" => {
                index += 1;
                parsed.socket = Some(args.get(index).cloned().ok_or("--socket needs a path")?);
            }
            "--list" => parsed.list = true,
            "--once" => parsed.once = true,
            "--plain" => parsed.plain = true,
            "--width" => {
                index += 1;
                let value = args.get(index).map_or(f64::NAN, |v| jsrt::number::parse(v));
                if !(jsrt::number::is_safe_integer(value) && value >= 20.0) {
                    return Err("--width must be an integer >= 20".into());
                }
                parsed.width = Some(value as u64);
            }
            other => return Err(format!("unknown option for ultron watch: {other}")),
        }
        index += 1;
    }
    Ok(parsed)
}

/// The `--list` lines: `[  child ]<name>\t<cwd>\tpid <pid>\t<socket>`.
pub fn list_lines(dir: &Path) -> String {
    list_servers(dir)
        .iter()
        .map(|s| {
            format!(
                "{}{}\t{}\tpid {}\t{}\n",
                if s.parent.is_some() { "  child " } else { "" },
                s.name,
                s.cwd,
                s.pid,
                s.socket
            )
        })
        .collect()
}

/// The session to watch: `--socket`, else the newest root server in the cwd, of this Claude Code session, or any.
pub fn resolve_socket(
    args: &WatchArgs,
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
    dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(socket) = &args.socket {
        return Ok(PathBuf::from(socket));
    }
    let by_cwd = find_server(
        &ServerQuery {
            cwd: Some(cwd.to_string()),
            ..ServerQuery::default()
        },
        dir,
    );
    let by_session = || {
        var("CLAUDE_CODE_SESSION_ID").filter(|v| !v.is_empty()).and_then(|id| {
            find_server(
                &ServerQuery {
                    claude_session_id: Some(id),
                    ..ServerQuery::default()
                },
                dir,
            )
        })
    };
    by_cwd
        .or_else(by_session)
        .or_else(|| list_servers(dir).into_iter().find(|s| s.parent.is_none()))
        .map(|s| PathBuf::from(s.socket))
        .ok_or_else(|| {
            "no running `ultron mcp` session found; start one with `ultron claude`, or pass --socket <path>".into()
        })
}

fn watch_style(plain: bool, cwd: &str, var: &dyn Fn(&str) -> Option<String>) -> RlmStyle {
    if plain {
        RlmStyle::plain()
    } else {
        RlmStyle::themed(std::rc::Rc::new(watch_theme(cwd, var)))
    }
}

fn write_once(
    parsed: &WatchArgs,
    keys: &tui::keybindings::KeybindingsManager,
    snapshot: &RlmSnapshot,
    status: &Value,
    style: &RlmStyle,
    plain: bool,
    out: &mut dyn std::io::Write,
) -> Result<i32, String> {
    let mut pane = RlmPane::new();
    let width = parsed.width.map_or_else(terminal_width, |w| w as usize);
    let lines = render_watch_frame(&mut pane, keys, snapshot, status, width, 40, style, false, 30);
    let text = lines.join("\n");
    let text = if plain {
        tui::utils::strip_terminal_sequences(&text)
    } else {
        text
    };
    out.write_all(format!("{text}\n").as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(0)
}

/// `ultron watch ...`; returns the exit code.
pub fn run(
    args: &[String],
    cwd: &str,
    var: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn std::io::Write,
) -> Result<i32, String> {
    let parsed = parse_watch_args(args)?;
    let dir = control_dir(var)?;
    if parsed.list {
        out.write_all(list_lines(&dir).as_bytes()).map_err(|e| e.to_string())?;
        return Ok(0);
    }
    let socket = resolve_socket(&parsed, cwd, var, &dir)?;
    let mut client = ControlClient::connect(&socket, Duration::from_secs(5))?;
    let mut clock = RlmClock::new();
    let mut poller = RlmPoller::new(WATCH_FRAME_LIMIT);
    let keys = tui::keybindings::KeybindingsManager::new(
        interactive::keybindings::native_app_keybindings(interactive::keybindings::Platform::current(false)),
        Vec::new(),
        Default::default(),
    );
    let plain = parsed.plain || !std::io::IsTerminal::is_terminal(&std::io::stdout());
    let style = watch_style(plain, cwd, var);
    let (snapshot, status) = poll_snapshot(&mut client, &mut poller, &mut clock, jsrt::date::now_ms() as f64);
    if parsed.once {
        return write_once(&parsed, &keys, &snapshot, &status, &style, plain, out);
    }
    live(client, poller, clock, keys, style, snapshot, status)?;
    Ok(0)
}

fn terminal_width() -> usize {
    match tui::terminal::size() {
        (0, _) => 100,
        (columns, _) => columns as usize,
    }
}

/// The theme the settings name (`initTheme(settings.getTheme())`): a built-in or `<agent dir>/themes/<name>.json`.
fn watch_theme(cwd: &str, var: &dyn Fn(&str) -> Option<String>) -> theme::Theme {
    let home = PathBuf::from(var("HOME").unwrap_or_default());
    let agent_dir = config::paths::agent_dir(var, &home);
    let settings = config::settings::SettingsManager::create(Path::new(cwd), &agent_dir, false);
    let mode = tui::image::color_mode(&tui::image::detect_capabilities(&|k| var(k), false, false));
    crate::themes::resolve(
        settings.theme_setting().as_deref(),
        var("COLORFGBG").as_deref(),
        &config::paths::AgentPaths::new(&agent_dir).custom_themes_dir(),
        mode,
    )
}

/// `pollSnapshot`: one poll of a session, everything a frame is drawn from (`now`: ms since the epoch): the server's
/// status, the inspections ([`RlmPoller`], at watch.ts's frame limit) and the root cells Claude Code ran. A failed
/// `rlm.pool` or `ctx.state` leaves its part empty, a failed `rlm.frames` or `instances.list` keeps the last answer;
/// a failed `agents.status` (or the server's own error) shows as the error.
pub fn poll_snapshot(
    client: &mut ControlClient,
    poller: &mut RlmPoller,
    clock: &mut RlmClock,
    now: f64,
) -> (RlmSnapshot, Value) {
    let timeout = Duration::from_secs(10);
    let status = client
        .request(claude_root::control::op::STATUS, Map::new(), timeout)
        .unwrap_or_else(|_| json!({}));
    poller.poll(&mut |request, payload| {
        let mut fields = Map::new();
        fields.insert("request".into(), request.into());
        fields.insert("payload".into(), payload);
        client.request(claude_root::control::op::INSPECT, fields, timeout)
    });
    let records = client
        .request(claude_root::control::op::CELLS, Map::new(), timeout)
        .ok();
    let cells: Vec<Value> = records
        .as_ref()
        .and_then(|r| r.at("cells").as_array())
        .into_iter()
        .flatten()
        .map(|cell| {
            let mut out = Map::new();
            out.insert("toolCallId".into(), json!(format!("cell-{}", cell.at("n"))));
            out.insert("code".into(), cell.at("code").clone());
            out.insert("status".into(), cell.at("status").clone());
            out.insert("startedAt".into(), cell.at("startedAt").clone());
            for key in ["endedAt", "output"] {
                if !cell.at(key).is_null() {
                    out.insert(key.into(), cell.at(key).clone());
                }
            }
            Value::Object(out)
        })
        .collect();
    let turn = cells.first().map(|c| RlmTurn {
        started_at: c.at("startedAt").as_f64().filter(|t| t.is_finite()),
        prompt: None,
    });
    let root_cell = cells.last().and_then(parse_cell);
    let shown = cells[cells.len().saturating_sub(12)..]
        .iter()
        .filter_map(parse_cell)
        .collect();
    let listing = poller.status().cloned().unwrap_or_default();
    let mut snapshot = poller.snapshot(listing, clock, now, root_cell, shown, turn);
    if snapshot.error.is_none() {
        snapshot.error = status.at("error").as_str().map(str::to_string);
    }
    (snapshot, status)
}

/// `headerLine`: "Ultron" and the server's status fields.
fn header_line(status: &Value, style: &RlmStyle) -> String {
    let text = |key: &str| status.at(key).as_str().filter(|s| !s.is_empty());
    let mut parts: Vec<String> = vec![text("cwd").unwrap_or("").to_string()];
    if let Some(id) = text("claudeSessionId") {
        parts.push(format!("claude {}", id.chars().take(8).collect::<String>()));
    }
    if status.at("ready").as_bool() == Some(false) {
        parts.push("starting".into());
    }
    if let Some(model) = text("frameModel") {
        parts.push(format!("frames {model}"));
    }
    if let Some(children) = text("children") {
        parts.push(format!("children {children}"));
    }
    if let Some(cells) = status.at("cells").as_f64() {
        parts.push(format!("{} cells", jsrt::number::to_string(cells)));
    }
    if let Some(pending) = status.at("pendingEvents").as_f64().filter(|n| *n != 0.0) {
        parts.push(format!("{} events waiting", jsrt::number::to_string(pending)));
    }
    parts.retain(|p| !p.is_empty());
    format!(
        "{} {}",
        style.bold(&style.fg(Fg::Accent, "Ultron")),
        style.fg(Fg::Muted, &parts.join(" · "))
    )
}

/// `renderWatchFrame`: header, the docked panel (at most 40% of `height`), a blank line, then the pane (the rest,
/// at least six rows). `pane_height` is the pane's own height, `focused` whether it takes keys.
#[expect(
    clippy::too_many_arguments,
    reason = "internal wiring helper; parameters match distinct caller inputs"
)]
pub fn render_watch_frame(
    pane: &mut RlmPane,
    keys: &tui::keybindings::KeybindingsManager,
    snapshot: &RlmSnapshot,
    status: &Value,
    width: usize,
    height: usize,
    style: &RlmStyle,
    focused: bool,
    pane_height: usize,
) -> Vec<String> {
    let header = tui::truncate_to_width(&header_line(status, style), width.max(1), "…", false);
    let options = rlm_views::graph::RlmViewOptions {
        style: style.clone(),
        spinner_frame: (snapshot.now / 100.0).floor() as i64,
        ..Default::default()
    };
    let max_rows = 6usize.max((height as f64 * 0.4).floor() as usize);
    let dock: Vec<String> =
        rlm_views::graph::render_rlm_dock(snapshot, width.saturating_sub(2).max(1), &options, max_rows)
            .into_iter()
            .map(|line| format!(" {line}"))
            .collect();
    let rest = 6usize.max(height.saturating_sub(dock.len() + 2));
    let pane_lines = pane.render(keys, snapshot, width, pane_height, focused, None, style);
    let mut lines = vec![header];
    lines.extend(dock);
    lines.push(String::new());
    lines.extend(pane_lines.into_iter().take(rest));
    lines
}

struct LiveState {
    client: ControlClient,
    poller: RlmPoller,
    clock: RlmClock,
    keys: tui::keybindings::KeybindingsManager,
    style: RlmStyle,
    snapshot: RlmSnapshot,
    status: Value,
    pane: RlmPane,
}

impl LiveState {
    fn paint_frame(
        &mut self,
        terminal: &mut tui::terminal::Terminal<std::io::Stdout>,
        screen: &mut tui::screen::AltScreen,
    ) -> Result<usize, String> {
        let (columns, rows) = tui::terminal::size();
        let (width, height) = (columns.max(20) as usize, rows.max(10) as usize);
        let pane_height = 6usize.max(height.saturating_sub((height as f64 * 0.4).floor() as usize + 3));
        let lines = render_watch_frame(
            &mut self.pane,
            &self.keys,
            &self.snapshot,
            &self.status,
            width,
            height,
            &self.style,
            true,
            pane_height,
        );
        terminal
            .write(&screen.paint(&lines, width, height))
            .map_err(|e| e.to_string())?;
        Ok(pane_height)
    }

    fn handle_recv(
        &mut self,
        recv: Result<String, std::sync::mpsc::RecvTimeoutError>,
        pane_height: usize,
        next_poll: &mut std::time::Instant,
    ) -> bool {
        match recv {
            Ok(data) if data == "q" || data == "\u{3}" => true,
            Ok(data) => {
                self.pane.handle_input(&self.keys, &data, &self.snapshot, pane_height)
                    == rlm_views::pane::PaneEvent::Close
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                (self.snapshot, self.status) = poll_snapshot(
                    &mut self.client,
                    &mut self.poller,
                    &mut self.clock,
                    jsrt::date::now_ms() as f64,
                );
                *next_poll = std::time::Instant::now() + POLL;
                false
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => true,
        }
    }
}

fn live_loop(
    terminal: &mut tui::terminal::Terminal<std::io::Stdout>,
    screen: &mut tui::screen::AltScreen,
    input: &std::sync::mpsc::Receiver<String>,
    state: &mut LiveState,
) -> Result<(), String> {
    terminal.write(&screen.enter()).map_err(|e| e.to_string())?;
    let mut next_poll = std::time::Instant::now() + POLL;
    loop {
        let pane_height = state.paint_frame(terminal, screen)?;
        let wait = next_poll.saturating_duration_since(std::time::Instant::now());
        if state.handle_recv(input.recv_timeout(wait), pane_height, &mut next_poll) {
            return Ok(());
        }
    }
}

/// The live view: the alternate screen, a poll every 500 ms, the pane's keys; `q` or Ctrl+C quits.
fn live(
    client: ControlClient,
    poller: RlmPoller,
    clock: RlmClock,
    keys: tui::keybindings::KeybindingsManager,
    style: RlmStyle,
    snapshot: RlmSnapshot,
    status: Value,
) -> Result<(), String> {
    let mut terminal = tui::terminal::Terminal::new(std::io::stdout());
    terminal.start(true).map_err(|e| e.to_string())?;
    let input = tui::terminal::spawn_stdin_pump();
    let mut screen = tui::screen::AltScreen::new();
    let mut state = LiveState {
        client,
        poller,
        clock,
        keys,
        style,
        snapshot,
        status,
        pane: RlmPane::new(),
    };
    let result = live_loop(&mut terminal, &mut screen, &input, &mut state);
    let _ = terminal.write(&screen.exit(&[], 1));
    let _ = terminal.stop();
    result
}
