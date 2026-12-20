//! Rust-only additions to the interactive TUI (rewriteplan "TUI (omp-inspired)"): turn-end notifications, the
//! terminal writer thread with frame pacing and the scrollback/live split, the status line, Vim mode, image paste
//! and attachments, syntect highlighting, and the extra autocomplete sources. Each is a [`QolSettings`] field read
//! from the merged settings; `ULTRON_TUI_PARITY=1` turns all of them off, so the TUI paints exactly what the
//! TypeScript client TUI paints (the tmux parity runs set it).
//!
//! Settings keys (all optional):
//! - `notifications`: bool or `"on"`/`"off"` (default on; `ULTRON_NOTIFICATIONS=off` still silences delivery).
//! - `tuiMode`: the alternate screen (fullscreen) by default, like the TypeScript native client, which always runs
//!   fullscreen; only an explicit `"regular"` uses the scrollback/live split.
//! - `terminal.writerThread`, `terminal.frameGate`: bool (default on).
//! - `statusLine`: bool, or `{enabled, preset, left, right, separator, symbols: "unicode"|"nerd"|"ascii", pr}`
//!   (default on, preset `default`, unicode symbols, no `gh` PR lookups).
//! - `vimMode`: bool (default off).
//! - `attachments`: bool (default on; `images.blockImages: true` turns it off).
//! - `markdown.syntaxHighlight`: bool (default on).
//! - `autocomplete.emoji`, `autocomplete.modelMentions` (default on), `autocomplete.githubRefs` (default off).
//! - `overlays`: bool (default on): the omp-inspired overlays (F5 retry, Alt+L display reset, Alt+A agent hub, the
//!   `/copy` picker, the Esc-Esc rewind selector and the model hub for `/model` and Ctrl+L).
//! - `terminal.linkHover`: bool or `"auto"` (default `"auto"`; `PI_LINK_HOVER=1|0|auto` under it): the fullscreen
//!   link under the pointer is underlined ([`tui::fullscreen::LinkHover`]). Links are not underlined otherwise (`plain_links`,
//!   not a setting).

use crate::json_ext::JsonExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use crate::autocomplete_sources::{
    ChainProvider, EmojiProvider, GhRefTitles, GithubRefProvider, MentionModel, ModelMentionProvider,
};
use crate::notify::{Message, NotificationService, Notifier, ProcessSink};
use crate::status_git::{GhPrLookup, GitSnapshot, GitWatcher, PrLookup};
use crate::status_line::{Preset, SegmentId, SeparatorStyle, StatusLineSettings, Symbols};
use ultron_json::JsonValue as Value;
use theme::{Fg, Theme};
use tui::autocomplete::{Autocomplete as AutocompleteProvider, CombinedAutocomplete as CombinedAutocompleteProvider, SlashCommand};
use tui::highlight::{HighlightColors, highlight_lines, supports_language};

use crate::app::App;
use crate::lane::ModelInfo;

/// The environment variable that turns every Rust-only addition off.
pub const PARITY_ENV: &str = "ULTRON_TUI_PARITY";
/// `1`, `0` or `auto`: `terminal.linkHover` when the setting is unset or `"auto"` (a setting wins, as with
/// `PI_HYPERLINKS` and `terminal.hyperlinks`).
pub const LINK_HOVER_ENV: &str = "PI_LINK_HOVER";
/// The model mention trigger (omp's): `@` stays file completion.
pub const MODEL_MENTION_TRIGGER: char = '^';

/// Glyph set of the status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusSymbols {
    #[default]
    Unicode,
    Nerd,
    Ascii,
}

impl StatusSymbols {
    pub fn symbols(self) -> Symbols {
        match self {
            Self::Unicode => Symbols::unicode(),
            Self::Nerd => Symbols::nerd(),
            Self::Ascii => Symbols::ascii(),
        }
    }
}

/// The `tuiMode` value that selects the scrollback/live split; every other value (and none) is fullscreen.
pub const SPLIT_TUI_MODE: &str = "regular";

/// Which Rust-only additions are on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QolSettings {
    /// A terminal notification when a turn ends (not for a turn the user aborted).
    pub notifications: bool,
    /// Frames go through the terminal writer thread (used by [`crate::run::run_stdout`]).
    pub tty_writer: bool,
    /// Frame pacing with output backpressure ([`tui::viewport::RenderGate`]).
    pub render_gate: bool,
    /// Finished transcript goes to the terminal's scrollback once; only the live area and the dock are repainted
    /// (main screen). Off (the default): the alternate-screen layout.
    pub viewport_split: bool,
    /// A status line above the editor.
    pub status_line: bool,
    pub status_layout: StatusLineSettings,
    pub status_symbols: StatusSymbols,
    /// `gh pr view` lookups for the `pr` segment (network, on the git watcher thread).
    pub status_pr: bool,
    /// Vim modal editing (starts in Insert mode).
    pub vim: bool,
    /// Pasted image paths and clipboard images become `[Image #N]` attachments, shown as chips.
    pub attachments: bool,
    /// syntect highlighting of `rlm` cells and fenced code blocks.
    pub highlight: bool,
    /// `:emoji` completion.
    pub autocomplete_emoji: bool,
    /// `^model` completion.
    pub autocomplete_models: bool,
    /// `#123` GitHub reference completion (titles through `gh`).
    pub autocomplete_github: bool,
    /// The omp-inspired overlays and keys (retry, display reset, agent hub, copy picker, rewind, model hub).
    pub overlays: bool,
    /// Markdown links keep only their colors (no underline) and carry their URL for the fullscreen viewport on
    /// every row they wrap onto; see [`crate::render_settings`].
    pub plain_links: bool,
    /// Underline the fullscreen link under the pointer, and the mouse tracking that takes.
    pub link_hover: tui::fullscreen::LinkHover,
}

impl Default for QolSettings {
    fn default() -> Self {
        Self {
            notifications: true,
            tty_writer: true,
            render_gate: true,
            viewport_split: false,
            status_line: true,
            status_layout: StatusLineSettings::default(),
            status_symbols: StatusSymbols::Unicode,
            status_pr: false,
            vim: false,
            attachments: true,
            highlight: true,
            autocomplete_emoji: true,
            autocomplete_models: true,
            autocomplete_github: false,
            overlays: true,
            plain_links: true,
            link_hover: tui::fullscreen::LinkHover::Auto,
        }
    }
}

fn flag(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "on" | "true" | "1" | "yes" => Some(true),
            "off" | "false" | "0" | "no" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// `terminal.linkHover`, else [`LINK_HOVER_ENV`], else `Auto`.
fn link_hover(setting: &Value, env: Option<String>) -> tui::fullscreen::LinkHover {
    match (setting.as_bool(), env.as_deref()) {
        (Some(true), _) | (None, Some("1")) => tui::fullscreen::LinkHover::On,
        (Some(false), _) | (None, Some("0")) => tui::fullscreen::LinkHover::Off,
        _ => tui::fullscreen::LinkHover::Auto,
    }
}

fn segments(v: &Value) -> Option<Vec<SegmentId>> {
    v.as_array().map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .filter_map(SegmentId::parse)
            .collect()
    })
}

impl QolSettings {
    /// Every addition off: the TypeScript client TUI's behavior.
    pub fn parity() -> Self {
        Self {
            notifications: false,
            tty_writer: false,
            render_gate: false,
            viewport_split: false,
            status_line: false,
            status_layout: StatusLineSettings::default(),
            status_symbols: StatusSymbols::Unicode,
            status_pr: false,
            vim: false,
            attachments: false,
            highlight: false,
            autocomplete_emoji: false,
            autocomplete_models: false,
            autocomplete_github: false,
            overlays: false,
            plain_links: false,
            link_hover: tui::fullscreen::LinkHover::Off,
        }
    }

    /// Whether anything is on (a parity build has nothing to start).
    pub fn any(&self) -> bool {
        *self != Self::parity()
    }
}

impl QolSettings {
    pub fn from_settings(settings: &Value, var: &dyn Fn(&str) -> Option<String>) -> Self {
        if var(PARITY_ENV).is_some_and(|v| v.trim() == "1") {
            return Self::parity();
        }
        let mut q = Self::default();
        let set = |field: &mut bool, v: &Value| {
            if let Some(b) = flag(v) {
                *field = b;
            }
        };
        set(&mut q.notifications, settings.at("notifications"));
        q.viewport_split = settings.at("tuiMode").as_str() == Some(SPLIT_TUI_MODE);
        set(&mut q.tty_writer, settings.at("terminal").at("writerThread"));
        set(&mut q.render_gate, settings.at("terminal").at("frameGate"));
        let status = &settings.at("statusLine");
        set(&mut q.status_line, status);
        if status.is_object() {
            set(&mut q.status_line, status.at("enabled"));
            set(&mut q.status_pr, status.at("pr"));
            let layout = &mut q.status_layout;
            layout.preset = status.at("preset").as_str().and_then(Preset::parse);
            layout.left = segments(status.at("left"));
            layout.right = segments(status.at("right"));
            layout.separator = status.at("separator").as_str().map(SeparatorStyle::parse);
            q.status_symbols = match status.at("symbols").as_str() {
                Some("nerd") => StatusSymbols::Nerd,
                Some("ascii") => StatusSymbols::Ascii,
                _ => StatusSymbols::Unicode,
            };
        }
        set(&mut q.vim, settings.at("vimMode"));
        set(&mut q.attachments, settings.at("attachments"));
        if settings.at("images").at("blockImages").as_bool() == Some(true) {
            q.attachments = false;
        }
        set(&mut q.highlight, settings.at("markdown").at("syntaxHighlight"));
        set(&mut q.autocomplete_emoji, settings.at("autocomplete").at("emoji"));
        set(&mut q.autocomplete_models, settings.at("autocomplete").at("modelMentions"));
        set(&mut q.autocomplete_github, settings.at("autocomplete").at("githubRefs"));
        set(&mut q.overlays, settings.at("overlays"));
        q.link_hover = link_hover(settings.at("terminal").at("linkHover"), var(LINK_HOVER_ENV));
        q
    }
}

/// A fenced code block highlighter: `(code, language)` to one styled string per line.
pub type CodeHighlight = Rc<dyn Fn(&str, Option<&str>) -> Vec<String>>;

/// Fenced code blocks: known languages through syntect, others in `mdCodeBlock` as before.
pub fn code_highlighter(theme: &Rc<Theme>) -> CodeHighlight {
    let colors = HighlightColors::from_theme(theme);
    let t = Rc::clone(theme);
    Rc::new(
        move |code: &str, lang: Option<&str>| match lang.filter(|l| supports_language(l)) {
            Some(lang) => highlight_lines(code, Some(lang), &colors),
            None => code.split('\n').map(|l| t.fg(Fg::MdCodeBlock, l)).collect(),
        },
    )
}

/// The editor's completion: slash commands and files, preceded by the enabled extra sources (each answers only
/// for its own syntax, so `/` and `@` still reach the command and file provider).
pub fn autocomplete_provider(
    commands: Vec<SlashCommand>,
    cwd: &str,
    fd_path: Option<PathBuf>,
    models: &[ModelInfo],
    qol: &QolSettings,
) -> Box<dyn AutocompleteProvider> {
    let combined = Box::new(CombinedAutocompleteProvider::new(commands, cwd, fd_path));
    if !(qol.autocomplete_emoji || qol.autocomplete_models || qol.autocomplete_github) {
        return combined;
    }
    let mut chain: Vec<Box<dyn AutocompleteProvider>> = Vec::new();
    if qol.autocomplete_models {
        chain.push(Box::new(ModelMentionProvider {
            models: models
                .iter()
                .map(|m| MentionModel {
                    selector: format!("{}/{}", m.provider, m.id),
                    name: m.name.clone(),
                })
                .collect(),
            trigger: MODEL_MENTION_TRIGGER,
        }));
    }
    if qol.autocomplete_github {
        chain.push(Box::new(GithubRefProvider {
            titles: GhRefTitles::gh(PathBuf::from(cwd), || {}).ok(),
        }));
    }
    if qol.autocomplete_emoji {
        chain.push(Box::new(EmojiProvider));
    }
    chain.push(combined);
    Box::new(ChainProvider::new(chain))
}

/// Where the status line's git fields come from (never blocks).
pub trait GitSource {
    fn snapshot(&self) -> GitSnapshot;
    /// Ask for a refresh (after a turn).
    fn refresh(&self) {}
}

impl GitSource for GitWatcher {
    fn snapshot(&self) -> GitSnapshot {
        GitWatcher::snapshot(self)
    }
    fn refresh(&self) {
        GitWatcher::refresh(self);
    }
}

/// Receives the notification for each finished turn.
pub type NotifyFn = Box<dyn FnMut(Message)>;

/// No PR lookups (`statusLine.pr` off).
struct NoPr;

impl PrLookup for NoPr {
    fn lookup(&mut self, _: &std::path::Path, _: &str) -> Option<(u64, String)> {
        None
    }
}

fn install_git_source(app: &mut App, status_pr: bool) -> std::io::Result<()> {
    let cwd = PathBuf::from(app.cwd());
    let watcher = if status_pr {
        GitWatcher::spawn(cwd, GhPrLookup, || {})?
    } else {
        GitWatcher::spawn(cwd, NoPr, || {})?
    };
    app.set_git_source(Box::new(watcher));
    Ok(())
}

fn install_notifications(app: &mut App, path_var: Option<String>) -> std::io::Result<()> {
    let out: Arc<Mutex<Vec<String>>> = app.side_writes();
    let sink = ProcessSink::new(
        move |data: &str| {
            out.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(data.to_string());
        },
        path_var,
    );
    let service = NotificationService::spawn(Notifier::detect(), sink)?;
    app.set_notify_sink(Box::new(move |m| service.notify(m)));
    Ok(())
}

/// Start what the enabled additions need on their own threads: the desktop clipboard (attachments, Vim yanks), the
/// git watcher (status line), the terminal notifier (its bytes reach the terminal through the paint loop), and
/// grammar warm-up (highlighting). Call once at startup, before the paint loop; fails when a thread cannot start.
pub fn install_services(app: &mut App, path_var: Option<String>) -> std::io::Result<()> {
    let qol = app.qol().clone();
    app.set_clipboard(tui::clipboard::ClipboardService::spawn(
        tui::clipboard::SystemClipboard::with_env(path_var.clone(), std::env::vars().collect()).with_native_images(),
    )?);
    app.set_url_opener(config::browser::browser_opener(
        path_var.clone(),
        std::env::var("HOME").ok(),
        config::browser::opener_vars(&|name| std::env::var(name).ok()),
    ));
    app.set_footer_branch(crate::footer_data::FooterBranch::spawn(
        PathBuf::from(app.cwd()),
        path_var.clone(),
        || {},
    ));
    if qol.status_line {
        install_git_source(app, qol.status_pr)?;
    }
    if qol.notifications {
        install_notifications(app, path_var)?;
    }
    if qol.highlight {
        std::thread::Builder::new()
            .name("highlight-warm".into())
            .spawn(tui::highlight::warm)?;
    }
    Ok(())
}
