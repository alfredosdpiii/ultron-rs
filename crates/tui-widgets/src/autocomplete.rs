//! Autocomplete interface and [`CombinedAutocomplete`]:
//! slash commands and their arguments, `@` fuzzy file search via `fd`, and directory path completion.
//!
//! Columns are byte offsets. Providers that may block return [`SuggestionsJob::Background`],
//! which the editor runs off the UI thread with an [`AbortSignal`].

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use proc_shim::command::{Command, Stdio};

use jsrt::collate::locale_compare;
use jsrt::path::{basename, dirname};
use jsrt::{string, utf16};
use tui_ansi::utils::is_cjk_punctuation;
use tui_input::fuzzy::fuzzy_filter;

const FD_POLL_INTERVAL: Duration = Duration::from_millis(5);
const FD_MAX_RESULTS: usize = 100;
const FUZZY_RESULT_LIMIT: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutocompleteItem {
    pub value: String,
    pub label: String,
    pub description: Option<String>,
}

impl AutocompleteItem {
    pub fn new(value: &str) -> Self {
        Self {
            value: value.into(),
            label: value.into(),
            description: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutocompleteSuggestions {
    pub items: Vec<AutocompleteItem>,
    /// Text replaced by the selected item, e.g. `/mo` or `src/`.
    pub prefix: String,
}

/// Lines and cursor position after applying a completion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub lines: Vec<String>,
    pub cursor_line: usize,
    pub cursor_col: usize,
}

/// Cancellation token for one autocomplete request; aborting terminates any in-flight `fd` child.
#[derive(Default)]
pub struct AbortSignal {
    aborted: AtomicBool,
}

impl AbortSignal {
    pub fn abort(&self) {
        self.aborted.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::SeqCst)
    }
}

/// Background work answering an autocomplete request off the UI thread.
pub type BackgroundSuggestions =
    Box<dyn FnOnce(&AbortSignal) -> Option<AutocompleteSuggestions> + Send>;

/// Immediate or background autocomplete result.
pub enum SuggestionsJob {
    Ready(Option<AutocompleteSuggestions>),
    Background(BackgroundSuggestions),
}

pub trait Autocomplete {
    /// Characters that trigger this provider at token boundaries.
    fn trigger_characters(&self) -> Vec<String> {
        Vec::new()
    }

    /// Computes suggestions synchronously on the calling thread.
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        force: bool,
    ) -> Option<AutocompleteSuggestions>;

    /// Returns either an immediate answer or background work for the editor to run off-thread.
    fn suggestions_job(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        force: bool,
    ) -> SuggestionsJob {
        SuggestionsJob::Ready(self.get_suggestions(lines, line, col, force))
    }

    fn apply_completion(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> Completion {
        apply_completion(lines, line, col, item, prefix)
    }

    /// Whether an explicit Tab should start file completion.
    fn should_trigger_file_completion(&self, _lines: &[String], _line: usize, _col: usize) -> bool {
        true
    }
}

/// Completions for a slash command's argument text; `None` when none apply.
pub type ArgumentCompletions = Box<dyn Fn(&str) -> Option<Vec<AutocompleteItem>>>;

/// Slash command definition.
pub struct SlashCommand {
    pub name: String,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    pub argument_completions: Option<ArgumentCompletions>,
}

/// Whitespace or CJK punctuation separating autocomplete tokens.
pub fn is_autocomplete_separator(ch: char) -> bool {
    string::is_space(ch) || is_cjk_punctuation(ch)
}

fn is_path_delimiter(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '"' | '\'' | '=')
}

fn find_last_delimiter(text: &str) -> Option<usize> {
    text.char_indices()
        .rev()
        .filter(|&(_, ch)| is_path_delimiter(ch) || is_autocomplete_separator(ch))
        .map(|(idx, _)| idx)
        .next()
}

fn find_unclosed_quote_start(text: &str) -> Option<usize> {
    let mut start = None;
    let mut open = false;
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'"' {
            open = !open;
            if open {
                start = Some(idx);
            }
        }
    }
    if open { start } else { None }
}

fn is_token_start(text: &str, index: usize) -> bool {
    text[..index]
        .chars()
        .next_back()
        .is_none_or(|ch| is_path_delimiter(ch) || is_autocomplete_separator(ch))
}

fn extract_quoted_prefix(text: &str) -> Option<&str> {
    let quote_idx = find_unclosed_quote_start(text)?;
    if quote_idx > 0 && text.as_bytes()[quote_idx - 1] == b'@' {
        return is_token_start(text, quote_idx - 1).then(|| &text[quote_idx - 1..]);
    }
    is_token_start(text, quote_idx).then(|| &text[quote_idx..])
}

fn parse_path_prefix(prefix: &str) -> (&str, bool, bool) {
    if let Some(rest) = prefix.strip_prefix("@\"") {
        (rest, true, true)
    } else if let Some(rest) = prefix.strip_prefix('"') {
        (rest, false, true)
    } else if let Some(rest) = prefix.strip_prefix('@') {
        (rest, true, false)
    } else {
        (prefix, false, false)
    }
}

fn build_completion_value(path: &str, is_at: bool, is_quoted: bool) -> String {
    let at = if is_at { "@" } else { "" };
    if is_quoted || path.chars().any(is_autocomplete_separator) {
        format!("{at}\"{path}\"")
    } else {
        format!("{at}{path}")
    }
}

fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_default()
}

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        let expanded = jsrt::path::join(&[&home_dir(), rest]);
        if path.ends_with('/') && !expanded.ends_with('/') {
            return format!("{expanded}/");
        }
        return expanded;
    }
    if path == "~" {
        return home_dir();
    }
    path.into()
}

fn regex_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ".*+?^${}()|[]\\".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn build_fd_path_query(query: &str) -> String {
    if !query.contains('/') {
        return query.into();
    }
    let trimmed = query.trim_matches('/');
    if trimmed.is_empty() {
        return query.into();
    }
    let sep = "[\\\\/]";
    let mut pattern = trimmed
        .split('/')
        .filter(|part| !part.is_empty())
        .map(regex_escape)
        .collect::<Vec<_>>()
        .join(sep);
    if query.ends_with('/') {
        pattern.push_str(sep);
    }
    pattern
}

#[derive(Clone, Debug)]
struct FdEntry {
    path: String,
    is_dir: bool,
}

fn build_fd_command(
    base_dir: &Path,
    fd_bin: &Path,
    query: &str,
    max_results: usize,
    max_depth: Option<usize>,
) -> Command {
    let mut cmd = Command::new(fd_bin);
    cmd.arg("--base-directory")
        .arg(base_dir)
        .args(["--max-results", &max_results.to_string()])
        .args(["--type", "f", "--type", "d", "--follow", "--hidden"])
        .args(["--exclude", ".git", "--exclude", ".git/*", "--exclude", ".git/**"]);
    if let Some(depth) = max_depth {
        cmd.args(["--max-depth", &depth.to_string()]);
    }
    if query.contains('/') {
        cmd.arg("--full-path");
    }
    if !query.is_empty() {
        cmd.arg(build_fd_path_query(query));
    }
    cmd
}

fn parse_fd_line(line: &str) -> Option<FdEntry> {
    if line.is_empty() {
        return None;
    }
    let is_dir = line.ends_with('/');
    let trimmed = line.strip_suffix('/').unwrap_or(line);
    if trimmed == ".git" || trimmed.starts_with(".git/") || trimmed.contains("/.git/") {
        return None;
    }
    Some(FdEntry {
        path: line.into(),
        is_dir,
    })
}

fn run_abortable_command(cmd: &mut Command, signal: &AbortSignal) -> Option<Vec<u8>> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout_pipe = child.stdout.take()?;

    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });

    let success = loop {
        if signal.is_aborted() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => std::thread::sleep(FD_POLL_INTERVAL),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    if signal.is_aborted() || !success {
        return None;
    }
    Some(bytes)
}

fn walk_with_fd(
    base_dir: &Path,
    fd_bin: &Path,
    query: &str,
    max_results: usize,
    max_depth: Option<usize>,
    signal: &AbortSignal,
) -> Vec<FdEntry> {
    if signal.is_aborted() {
        return Vec::new();
    }

    let mut cmd = build_fd_command(base_dir, fd_bin, query, max_results, max_depth);
    let Some(output) = run_abortable_command(&mut cmd, signal) else {
        return Vec::new();
    };
    if output.is_empty() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&output);
    stdout
        .trim_matches(string::is_space)
        .split('\n')
        .filter_map(parse_fd_line)
        .collect()
}

fn score_entry(path: &str, query: &str, is_dir: bool) -> u32 {
    let name = basename(path).to_lowercase();
    let lower_query = query.to_lowercase();
    let mut score = if name == lower_query {
        100
    } else if name.starts_with(&lower_query) {
        80
    } else if name.contains(&lower_query) {
        50
    } else if path.to_lowercase().contains(&lower_query) {
        30
    } else {
        0
    };
    if is_dir && score > 0 {
        score += 10;
    }
    score
}

/// Slash commands, `@` fuzzy file search, and directory path completion.
pub struct CombinedAutocomplete {
    pub commands: Vec<SlashCommand>,
    pub base_path: PathBuf,
    pub fd_path: Option<PathBuf>,
}

fn slash_command_item(cmd: &SlashCommand) -> AutocompleteItem {
    let desc = cmd.description.clone().unwrap_or_default();
    let full = match &cmd.argument_hint {
        Some(hint) if !hint.is_empty() && !desc.is_empty() => format!("{hint} — {desc}"),
        Some(hint) if !hint.is_empty() => hint.clone(),
        _ => desc,
    };
    AutocompleteItem {
        value: cmd.name.clone(),
        label: cmd.name.clone(),
        description: (!full.is_empty()).then_some(full),
    }
}

fn item_value(item: &AutocompleteItem) -> String {
    item.value.clone()
}

fn item_strip_skill(item: &AutocompleteItem) -> String {
    item.value
        .strip_prefix("skill:")
        .unwrap_or(&item.value)
        .to_string()
}

fn entry_is_dir(entry: &std::fs::DirEntry, search_dir: &Path, name: &str) -> bool {
    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
        return true;
    }
    entry.file_type().is_ok_and(|kind| kind.is_symlink())
        && std::fs::metadata(search_dir.join(name)).is_ok_and(|meta| meta.is_dir())
}

fn format_slash_relative(raw: &str, name: &str) -> String {
    if let Some(home_rel) = raw.strip_prefix("~/") {
        let dir = dirname(home_rel);
        return if dir == "." {
            format!("~/{name}")
        } else {
            format!("~/{}", jsrt::path::join(&[&dir, name]))
        };
    }
    if raw.starts_with('/') {
        let dir = dirname(raw);
        return if dir == "/" {
            format!("/{name}")
        } else {
            format!("{dir}/{name}")
        };
    }
    let joined = jsrt::path::join(&[&dirname(raw), name]);
    if raw.starts_with("./") && !joined.starts_with("./") {
        format!("./{joined}")
    } else {
        joined
    }
}

fn format_relative_path(raw: &str, name: &str) -> String {
    if raw.ends_with('/') {
        format!("{raw}{name}")
    } else if raw.contains('/') || raw.contains('\\') {
        format_slash_relative(raw, name)
    } else if raw.starts_with('~') {
        format!("~/{name}")
    } else {
        name.to_string()
    }
}

fn build_file_item(
    raw: &str,
    name: String,
    is_dir: bool,
    is_at: bool,
    is_quoted: bool,
) -> AutocompleteItem {
    let relative = format_relative_path(raw, &name).replace('\\', "/");
    let path_value = if is_dir {
        format!("{relative}/")
    } else {
        relative
    };
    AutocompleteItem {
        value: build_completion_value(&path_value, is_at, is_quoted),
        label: if is_dir { format!("{name}/") } else { name },
        description: None,
    }
}

fn cmp_file_items(lhs: &AutocompleteItem, rhs: &AutocompleteItem) -> std::cmp::Ordering {
    let (lhs_dir, rhs_dir) = (lhs.label.ends_with('/'), rhs.label.ends_with('/'));
    rhs_dir
        .cmp(&lhs_dir)
        .then_with(|| locale_compare(&lhs.label, &rhs.label))
}

impl CombinedAutocomplete {
    pub fn new(
        commands: Vec<SlashCommand>,
        base_path: impl Into<PathBuf>,
        fd_path: Option<PathBuf>,
    ) -> Self {
        Self {
            commands,
            base_path: base_path.into(),
            fd_path,
        }
    }

    fn slash_command_names(&self, text: &str) -> Option<AutocompleteSuggestions> {
        let prefix = &text[1..];
        let items: Vec<AutocompleteItem> = self.commands.iter().map(slash_command_item).collect();
        let key_fn = if prefix.starts_with("skill:") {
            item_value
        } else {
            item_strip_skill
        };
        let filtered = fuzzy_filter(&items, prefix, key_fn);
        if filtered.is_empty() {
            return None;
        }
        Some(AutocompleteSuggestions {
            items: filtered,
            prefix: text.to_string(),
        })
    }

    fn slash_command_args(&self, text: &str, space: usize) -> Option<AutocompleteSuggestions> {
        let (name, argument) = (&text[1..space], &text[space + 1..]);
        let complete = self
            .commands
            .iter()
            .find(|cmd| cmd.name == name)?
            .argument_completions
            .as_ref()?;
        let items = complete(argument).filter(|items| !items.is_empty())?;
        Some(AutocompleteSuggestions {
            items,
            prefix: argument.to_string(),
        })
    }

    fn slash_suggestions(&self, text: &str) -> Option<AutocompleteSuggestions> {
        match text.find(' ') {
            None => self.slash_command_names(text),
            Some(space) => self.slash_command_args(text, space),
        }
    }

    fn extract_at_prefix<'a>(&self, text: &'a str) -> Option<&'a str> {
        if let Some(quoted) = extract_quoted_prefix(text)
            && quoted.starts_with("@\"")
        {
            return Some(quoted);
        }
        let start = find_last_delimiter(text)
            .map_or(0, |idx| idx + text[idx..].chars().next().map_or(1, char::len_utf8));
        text[start..].starts_with('@').then(|| &text[start..])
    }

    fn extract_path_prefix<'a>(&self, text: &'a str, force: bool) -> Option<&'a str> {
        if let Some(quoted) = extract_quoted_prefix(text) {
            return Some(quoted);
        }
        let start = find_last_delimiter(text)
            .map_or(0, |idx| idx + text[idx..].chars().next().map_or(1, char::len_utf8));
        let prefix = &text[start..];
        if force || prefix.contains('/') || prefix.starts_with('.') || prefix.starts_with("~/") {
            return Some(prefix);
        }
        let ends_at_separator = text.chars().next_back().is_some_and(is_autocomplete_separator);
        (prefix.is_empty() && ends_at_separator).then_some(prefix)
    }

    fn resolve_dir(&self, raw: &str, expanded: &str) -> PathBuf {
        if raw.starts_with('~') || expanded.starts_with('/') {
            PathBuf::from(expanded)
        } else {
            PathBuf::from(jsrt::path::join(&[
                &self.base_path.display().to_string(),
                expanded,
            ]))
        }
    }

    fn resolve_file_search(&self, raw: &str, expanded: &str) -> (PathBuf, String) {
        let is_root = matches!(raw, "" | "./" | "../" | "~" | "~/" | "/");
        if is_root || raw.ends_with('/') {
            return (self.resolve_dir(raw, expanded), String::new());
        }
        let dir = dirname(expanded);
        let file = basename(expanded).to_string();
        let search_dir = if raw.starts_with('~') || expanded.starts_with('/') {
            PathBuf::from(dir)
        } else {
            PathBuf::from(jsrt::path::join(&[
                &self.base_path.display().to_string(),
                &dir,
            ]))
        };
        (search_dir, file)
    }

    fn file_suggestions(&self, prefix: &str) -> Vec<AutocompleteItem> {
        let (raw, is_at, is_quoted) = parse_path_prefix(prefix);
        let expanded = if raw.starts_with('~') {
            expand_home(raw)
        } else {
            raw.to_string()
        };
        let (search_dir, search_prefix) = self.resolve_file_search(raw, &expanded);
        let Ok(entries) = std::fs::read_dir(&search_dir) else {
            return Vec::new();
        };

        let lower_prefix = search_prefix.to_lowercase();
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !name.to_lowercase().starts_with(&lower_prefix) {
                continue;
            }
            let is_dir = entry_is_dir(&entry, &search_dir, &name);
            out.push(build_file_item(raw, name, is_dir, is_at, is_quoted));
        }

        out.sort_by(cmp_file_items);
        out
    }
}

fn resolve_scoped_query(base_path: &Path, raw: &str) -> Option<(PathBuf, String, String)> {
    let normalized = raw.replace('\\', "/");
    let slash = normalized.rfind('/')?;
    let display_base = normalized[..=slash].to_string();
    let query = normalized[slash + 1..].to_string();
    let base_dir = if display_base.starts_with("~/") {
        PathBuf::from(expand_home(&display_base))
    } else if display_base.starts_with('/') {
        PathBuf::from(&display_base)
    } else {
        PathBuf::from(jsrt::path::join(&[
            &base_path.display().to_string(),
            &display_base,
        ]))
    };
    std::fs::metadata(&base_dir)
        .ok()?
        .is_dir()
        .then_some((base_dir, query, display_base))
}

fn merge_fd_entries(entries: &mut Vec<FdEntry>, extra: Vec<FdEntry>) {
    for entry in extra {
        if !entries.iter().any(|existing| existing.path == entry.path) {
            entries.push(entry);
        }
    }
}

fn score_fd_entry(entry: &FdEntry, query: &str) -> u32 {
    if query.is_empty() {
        1
    } else {
        score_entry(&entry.path, query, entry.is_dir)
    }
}

fn path_depth(path: &str) -> usize {
    path.split('/').filter(|part| !part.is_empty()).count()
}

fn cmp_scored_entries(
    (lhs_score, lhs): &(u32, FdEntry),
    (rhs_score, rhs): &(u32, FdEntry),
) -> std::cmp::Ordering {
    rhs_score
        .cmp(lhs_score)
        .then_with(|| path_depth(&lhs.path).cmp(&path_depth(&rhs.path)))
        .then_with(|| utf16::len(&lhs.path).cmp(&utf16::len(&rhs.path)))
        .then_with(|| locale_compare(&lhs.path, &rhs.path))
}

fn build_fuzzy_item(
    entry: FdEntry,
    scoped_base: Option<&str>,
    is_quoted: bool,
) -> AutocompleteItem {
    let without_slash = if entry.is_dir {
        &entry.path[..entry.path.len() - 1]
    } else {
        &entry.path[..]
    };
    let display = match scoped_base {
        Some("/") => format!("/{without_slash}"),
        Some(base) => format!("{base}{without_slash}"),
        None => without_slash.to_string(),
    };
    let name = basename(without_slash);
    let completion = if entry.is_dir {
        format!("{display}/")
    } else {
        display.clone()
    };
    AutocompleteItem {
        value: build_completion_value(&completion, true, is_quoted),
        label: if entry.is_dir {
            format!("{name}/")
        } else {
            name.to_string()
        },
        description: Some(display),
    }
}

fn fuzzy_file_suggestions(
    base_path: &Path,
    fd_bin: &Path,
    query: &str,
    is_quoted: bool,
    signal: &AbortSignal,
) -> Vec<AutocompleteItem> {
    if signal.is_aborted() {
        return Vec::new();
    }

    let scoped = resolve_scoped_query(base_path, query);
    let (base, fd_query) = match &scoped {
        Some((dir, scoped_query, _)) => (dir.clone(), scoped_query.clone()),
        None => (base_path.to_path_buf(), query.to_string()),
    };

    let mut entries = walk_with_fd(&base, fd_bin, &fd_query, FD_MAX_RESULTS, Some(1), signal);
    let recursive = walk_with_fd(&base, fd_bin, &fd_query, FD_MAX_RESULTS, None, signal);
    if signal.is_aborted() {
        return Vec::new();
    }

    merge_fd_entries(&mut entries, recursive);
    let mut scored: Vec<(u32, FdEntry)> = entries
        .into_iter()
        .filter_map(|entry| {
            let score = score_fd_entry(&entry, &fd_query);
            (score > 0).then_some((score, entry))
        })
        .collect();
    scored.sort_by(cmp_scored_entries);

    let scoped_base = scoped.as_ref().map(|(_, _, base_str)| base_str.as_str());
    scored
        .into_iter()
        .take(FUZZY_RESULT_LIMIT)
        .map(|(_, entry)| build_fuzzy_item(entry, scoped_base, is_quoted))
        .collect()
}

impl Autocomplete for CombinedAutocomplete {
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        force: bool,
    ) -> Option<AutocompleteSuggestions> {
        match self.suggestions_job(lines, line, col, force) {
            SuggestionsJob::Ready(answer) => answer,
            SuggestionsJob::Background(job) => job(&AbortSignal::default()),
        }
    }

    fn suggestions_job(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        force: bool,
    ) -> SuggestionsJob {
        let text = lines.get(line).map_or("", |row| &row[..col.min(row.len())]);
        if let Some(at_prefix) = self.extract_at_prefix(text) {
            let Some(fd_bin) = self.fd_path.clone() else {
                return SuggestionsJob::Ready(None);
            };
            let (raw, _, is_quoted) = parse_path_prefix(at_prefix);
            let raw = raw.to_string();
            let prefix = at_prefix.to_string();
            let base = self.base_path.clone();
            return SuggestionsJob::Background(Box::new(move |signal: &AbortSignal| {
                let items = fuzzy_file_suggestions(&base, &fd_bin, &raw, is_quoted, signal);
                (!items.is_empty()).then_some(AutocompleteSuggestions { items, prefix })
            }));
        }

        if !force && text.starts_with('/') {
            return SuggestionsJob::Ready(self.slash_suggestions(text));
        }

        let Some(prefix) = self.extract_path_prefix(text, force) else {
            return SuggestionsJob::Ready(None);
        };
        let items = self.file_suggestions(prefix);
        SuggestionsJob::Ready((!items.is_empty()).then(|| AutocompleteSuggestions {
            items,
            prefix: prefix.to_string(),
        }))
    }

    fn should_trigger_file_completion(&self, lines: &[String], line: usize, col: usize) -> bool {
        let text = lines.get(line).map_or("", |row| &row[..col.min(row.len())]);
        let trimmed = text.trim_matches(string::is_space);
        !(trimmed.starts_with('/') && !trimmed.contains(' '))
    }
}

fn trim_closing_quote<'a>(after: &'a str, prefix: &str, value: &str) -> &'a str {
    let quoted = prefix.starts_with('"') || prefix.starts_with("@\"");
    match after.strip_prefix('"') {
        Some(rest) if quoted && value.ends_with('"') => rest,
        _ => after,
    }
}

fn completion_cursor_offset(value: &str, is_dir: bool) -> usize {
    if is_dir && value.ends_with('"') {
        value.len() - 1
    } else {
        value.len()
    }
}

fn format_completion_line(
    before: &str,
    after: &str,
    prefix: &str,
    item: &AutocompleteItem,
) -> (String, usize) {
    let value = item.value.as_str();
    let after = trim_closing_quote(after, prefix, value);
    let is_dir = item.label.ends_with('/');
    let offset = completion_cursor_offset(value, is_dir);

    let is_slash_command = prefix.starts_with('/')
        && before.trim_matches(string::is_space).is_empty()
        && !prefix[1..].contains('/');
    if is_slash_command {
        return (
            format!("{before}/{value} {after}"),
            before.len() + value.len() + 2,
        );
    }

    if prefix.starts_with('@') {
        let suffix = if is_dir { "" } else { " " };
        return (
            format!("{before}{value}{suffix}{after}"),
            before.len() + offset + suffix.len(),
        );
    }

    (format!("{before}{value}{after}"), before.len() + offset)
}

/// Replaces `prefix` immediately before `(line, col)` with `item`.
pub fn apply_completion(
    lines: &[String],
    line: usize,
    col: usize,
    item: &AutocompleteItem,
    prefix: &str,
) -> Completion {
    let current = lines.get(line).map_or("", String::as_str);
    let before = &current[..col.saturating_sub(prefix.len())];
    let after = &current[col..];
    let (new_line, cursor_col) = format_completion_line(before, after, prefix, item);

    let mut new_lines = lines.to_vec();
    if let Some(target) = new_lines.get_mut(line) {
        *target = new_line;
    }
    Completion {
        lines: new_lines,
        cursor_line: line,
        cursor_col,
    }
}
