//! Autocomplete picker integration for [`Editor`]: trigger detection, debouncing,
//! background worker execution, keyboard navigation, and mouse selection.

use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jsrt::string;
use tui_ansi::utils::{is_cjk_break, visible_width};
use tui_input::mouse::{MouseButton, MouseEvent, MouseEventType, MouseResult};

use super::Editor;
use crate::autocomplete::{
    AbortSignal, Autocomplete, AutocompleteItem, AutocompleteSuggestions, BackgroundSuggestions,
    SuggestionsJob, is_autocomplete_separator,
};
use crate::select::{SelectAction, SelectEvent, SelectItem, SelectList};

pub(super) const DEFAULT_TRIGGER_CHARACTERS: [char; 2] = ['@', '#'];

/// Delay before an `@`/trigger-character request runs.
pub const AUTOCOMPLETE_DEBOUNCE_MS: u64 = 20;

const SLASH_MIN_PRIMARY_COL: usize = 12;
const SLASH_MAX_PRIMARY_COL: usize = 32;

/// Called on the worker thread after an answer is ready for [`Editor::poll_autocomplete`].
pub type AutocompleteWaker = Arc<dyn Fn() + Send + Sync>;

type Answer = (u64, Option<AutocompleteSuggestions>);
type Job = (u64, BackgroundSuggestions, Arc<AbortSignal>);

pub(super) struct Running {
    id: u64,
    signal: Arc<AbortSignal>,
    text: String,
    line: usize,
    col: usize,
    force: bool,
    explicit_tab: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.signal.abort();
    }
}

#[derive(Default)]
pub(super) struct Worker {
    jobs: Option<Sender<Job>>,
    answers: Option<Receiver<Answer>>,
    waker: Arc<Mutex<Option<AutocompleteWaker>>>,
    next_id: u64,
}

fn run_worker_loop(
    queue: Receiver<Job>,
    reply: Sender<Answer>,
    waker: Arc<Mutex<Option<AutocompleteWaker>>>,
) {
    for (job_id, work, sig) in queue {
        let answer = if sig.is_aborted() { None } else { work(&sig) };
        if reply.send((job_id, answer)).is_err() {
            return;
        }
        let wake = waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

impl Worker {
    fn ensure_started(&mut self) {
        if self.jobs.is_some() {
            return;
        }
        let (jobs, queue) = mpsc::channel::<Job>();
        let (reply, answers) = mpsc::channel::<Answer>();
        let waker = Arc::clone(&self.waker);
        let spawned = std::thread::Builder::new()
            .name("autocomplete".into())
            .spawn(move || run_worker_loop(queue, reply, waker));
        if spawned.is_ok() {
            self.jobs = Some(jobs);
            self.answers = Some(answers);
        }
    }

    fn submit(&mut self, job: BackgroundSuggestions, signal: Arc<AbortSignal>) -> Option<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.ensure_started();
        let jobs = self.jobs.as_ref()?;
        jobs.send((id, job, signal)).ok()?;
        Some(id)
    }
}

pub(super) struct Picker {
    pub(super) list: SelectList,
    prefix: String,
    force: bool,
}

fn ends_with_trigger_token(text: &str, heads: &[char], quoted_at: bool) -> bool {
    let boundaries = std::iter::once(0).chain(
        text.char_indices()
            .filter(|&(_, ch)| is_autocomplete_separator(ch))
            .map(|(idx, ch)| idx + ch.len_utf8()),
    );
    for start in boundaries {
        let rest = &text[start..];
        if quoted_at
            && rest
                .strip_prefix("@\"")
                .is_some_and(|quoted| !quoted.contains('"'))
        {
            return true;
        }
        let mut chars = rest.chars();
        if let Some(first) = chars.next()
            && heads.contains(&first)
            && !chars.as_str().chars().any(is_autocomplete_separator)
        {
            return true;
        }
    }
    false
}

fn single_char(text: &str) -> Option<char> {
    let mut iter = text.chars();
    match (iter.next(), iter.next()) {
        (Some(ch), None) => Some(ch),
        _ => None,
    }
}

fn is_word_or_path_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') || is_cjk_break(ch)
}

fn to_select_item(item: &AutocompleteItem) -> SelectItem {
    SelectItem {
        value: item.value.clone(),
        label: item.label.clone(),
        description: item.description.clone(),
    }
}

impl Editor {
    pub fn set_autocomplete(&mut self, source: Box<dyn Autocomplete>) {
        self.cancel_autocomplete();
        let mut chars = DEFAULT_TRIGGER_CHARACTERS.to_vec();
        for trigger in source.trigger_characters() {
            let Some(ch) = single_char(&trigger) else {
                continue;
            };
            if ch.len_utf16() != 1 || ch == '/' || string::is_space(ch) || chars.contains(&ch) {
                continue;
            }
            chars.push(ch);
        }
        self.trigger_chars = chars;
        self.provider = Some(source);
    }

    pub fn autocomplete_max_visible(&self) -> usize {
        self.autocomplete_max_visible
    }

    /// Clamps maximum visible picker rows to `3..=20`.
    pub fn set_autocomplete_max_visible(&mut self, max_visible: usize) {
        self.autocomplete_max_visible = max_visible.clamp(3, 20);
    }

    pub fn set_padding_x(&mut self, padding: usize) {
        self.padding_x = padding;
    }

    pub fn is_showing_autocomplete(&self) -> bool {
        self.picker.is_some()
    }

    pub fn has_pending_autocomplete(&self) -> bool {
        self.pending_request.is_some()
    }

    pub fn fire_autocomplete_debounce(&mut self) {
        if let Some((force, explicit_tab)) = self.pending_request.take() {
            self.run_autocomplete_request(force, explicit_tab);
        }
    }

    fn before_cursor(&self) -> &str {
        &self.line()[..self.cursor_col]
    }

    fn trigger_pattern(&self, text: &str) -> bool {
        ends_with_trigger_token(text, &self.trigger_chars, true)
    }

    fn debounce_pattern(&self, text: &str) -> bool {
        let without_at: Vec<char> = self
            .trigger_chars
            .iter()
            .copied()
            .filter(|&ch| ch != '@')
            .collect();
        ends_with_trigger_token(text, &without_at, false)
            || ends_with_trigger_token(text, &['@'], true)
    }

    fn is_at_start_of_message(&self) -> bool {
        self.cursor_line == 0 && matches!(string::trim(self.before_cursor()), "" | "/")
    }

    fn is_in_slash_command_context(&self, before: &str) -> bool {
        self.cursor_line == 0 && before.trim_start_matches(string::is_space).starts_with('/')
    }

    fn in_completion_context(&self, before: &str) -> bool {
        self.is_in_slash_command_context(before) || self.trigger_pattern(before)
    }

    pub(super) fn after_insert_character(&mut self, inserted: &str) {
        if self.picker.is_some() {
            self.update_autocomplete();
            return;
        }
        let before = self.before_cursor().to_string();
        if inserted == "/" && self.is_at_start_of_message() {
            self.request_autocomplete(false, false);
            return;
        }
        if single_char(inserted).is_some_and(|ch| self.trigger_chars.contains(&ch)) {
            if self.trigger_pattern(&before) {
                self.request_autocomplete(false, false);
            }
            return;
        }
        if inserted.chars().any(is_word_or_path_char) && self.in_completion_context(&before) {
            self.request_autocomplete(false, false);
        }
    }

    pub(super) fn after_delete(&mut self) {
        if self.picker.is_some() {
            self.update_autocomplete();
            return;
        }
        let before = self.before_cursor().to_string();
        if self.is_in_slash_command_context(&before) || self.trigger_pattern(&before) {
            self.request_autocomplete(false, false);
        }
    }

    pub(super) fn update_autocomplete(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        if self.provider.is_none() {
            return;
        }
        let force = picker.force;
        self.request_autocomplete(force, false);
    }

    pub(super) fn handle_tab_completion(&mut self) {
        if self.provider.is_none() {
            return;
        }
        let before = self.before_cursor().to_string();
        let in_slash_name = self.is_in_slash_command_context(&before)
            && !before.trim_start_matches(string::is_space).contains(' ');
        if in_slash_name {
            self.request_autocomplete(false, true);
        } else {
            self.request_autocomplete(true, true);
        }
    }

    fn request_autocomplete(&mut self, force: bool, explicit_tab: bool) {
        let Some(provider) = &self.provider else {
            return;
        };
        if force
            && !provider.should_trigger_file_completion(&self.lines, self.cursor_line, self.cursor_col)
        {
            return;
        }
        self.pending_request = None;
        self.running = None;
        if !explicit_tab && !force && self.debounce_pattern(self.before_cursor()) {
            self.pending_request = Some((force, explicit_tab));
            return;
        }
        self.run_autocomplete_request(force, explicit_tab);
    }

    fn start_background_job(
        &mut self,
        job: BackgroundSuggestions,
        force: bool,
        explicit_tab: bool,
    ) {
        let signal = Arc::new(AbortSignal::default());
        let Some(id) = self.worker.submit(job, Arc::clone(&signal)) else {
            self.apply_answer(None, force, explicit_tab);
            return;
        };
        self.running = Some(Running {
            id,
            signal,
            text: self.text(),
            line: self.cursor_line,
            col: self.cursor_col,
            force,
            explicit_tab,
        });
    }

    fn run_autocomplete_request(&mut self, force: bool, explicit_tab: bool) {
        let Some(provider) = &self.provider else {
            return;
        };
        self.running = None;
        match provider.suggestions_job(&self.lines, self.cursor_line, self.cursor_col, force) {
            SuggestionsJob::Ready(suggestions) => {
                self.apply_answer(suggestions, force, explicit_tab);
            }
            SuggestionsJob::Background(job) => {
                self.start_background_job(job, force, explicit_tab);
            }
        }
    }

    fn apply_answer(
        &mut self,
        suggestions: Option<AutocompleteSuggestions>,
        force: bool,
        explicit_tab: bool,
    ) {
        let Some(suggestions) = suggestions.filter(|res| !res.items.is_empty()) else {
            self.cancel_autocomplete();
            return;
        };
        if force && explicit_tab && suggestions.items.len() == 1 {
            let item = suggestions.items[0].clone();
            self.apply_item(&item, &suggestions.prefix);
            self.changed();
            return;
        }
        self.show_suggestions(suggestions, force);
    }

    pub fn set_autocomplete_waker(&mut self, waker: impl Fn() + Send + Sync + 'static) {
        *self
            .worker
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(waker));
    }

    pub fn is_autocomplete_running(&self) -> bool {
        self.running.is_some()
    }

    /// Applies any arrived background answers without blocking; returns true if state changed.
    pub fn poll_autocomplete(&mut self) -> bool {
        let mut changed = false;
        while let Some(answer) = self
            .worker
            .answers
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
        {
            changed |= self.take_answer(answer);
        }
        changed
    }

    /// Waits up to `timeout` for the running autocomplete job to finish and applies it.
    pub fn wait_autocomplete(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut changed = false;
        while self.running.is_some() {
            let Some(answers) = &self.worker.answers else {
                break;
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            match answers.recv_timeout(remaining) {
                Ok(answer) => changed |= self.take_answer(answer),
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        changed
    }

    fn take_answer(&mut self, (id, suggestions): Answer) -> bool {
        if self.running.as_ref().is_none_or(|run| run.id != id) {
            return false;
        }
        let Some(running) = self.running.take() else {
            return false;
        };
        let current = !running.signal.is_aborted()
            && self.text() == running.text
            && self.cursor_line == running.line
            && self.cursor_col == running.col;
        if !current {
            return false;
        }
        self.apply_answer(suggestions, running.force, running.explicit_tab);
        true
    }

    fn show_suggestions(&mut self, suggestions: AutocompleteSuggestions, force: bool) {
        let items: Vec<SelectItem> = suggestions.items.iter().map(to_select_item).collect();
        let mut list = SelectList::new(
            items,
            self.autocomplete_max_visible,
            Rc::clone(&self.select_list_theme),
        );
        if suggestions.prefix.starts_with('/') {
            list.min_primary_column_width = Some(SLASH_MIN_PRIMARY_COL);
            list.max_primary_column_width = Some(SLASH_MAX_PRIMARY_COL);
        }
        if !suggestions.prefix.is_empty() {
            let items = &suggestions.items;
            let best = items
                .iter()
                .position(|item| item.value == suggestions.prefix)
                .or_else(|| {
                    items
                        .iter()
                        .position(|item| item.value.starts_with(&suggestions.prefix))
                });
            if let Some(idx) = best {
                list.set_selected_index(idx);
            }
        }
        self.picker = Some(Picker {
            list,
            prefix: suggestions.prefix,
            force,
        });
    }

    fn apply_item(&mut self, item: &AutocompleteItem, prefix: &str) {
        let Some(provider) = &self.provider else {
            return;
        };
        let result =
            provider.apply_completion(&self.lines, self.cursor_line, self.cursor_col, item, prefix);
        self.push_undo();
        self.last_action = None;
        self.lines = result.lines;
        self.cursor_line = result.cursor_line;
        self.set_cursor_col(result.cursor_col);
    }

    fn apply_selected(&mut self) -> bool {
        let Some(picker) = &self.picker else {
            return false;
        };
        let Some(selected) = picker.list.selected_item() else {
            return false;
        };
        let item = AutocompleteItem {
            value: selected.value.clone(),
            label: selected.label.clone(),
            description: selected.description.clone(),
        };
        let prefix = picker.prefix.clone();
        self.apply_item(&item, &prefix);
        true
    }

    fn move_picker_selection(&mut self, up: bool) {
        let action = if up {
            SelectAction::Up
        } else {
            SelectAction::Down
        };
        if let Some(picker) = &mut self.picker {
            picker.list.apply_action(action);
        }
    }

    fn accept_picker_tab(&mut self) {
        if self.apply_selected() {
            self.cancel_autocomplete();
            self.changed();
        }
    }

    fn confirm_picker(&mut self) -> bool {
        let slash = self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.prefix.starts_with('/'));
        if !self.apply_selected() {
            return true;
        }
        self.cancel_autocomplete();
        if slash {
            return true;
        }
        self.changed();
        false
    }

    pub(super) fn handle_picker_key(&mut self, data: &str) -> bool {
        if self.keys.matches(data, "tui.select.cancel") {
            self.cancel_autocomplete();
            return false;
        }
        if self.keys.matches(data, "tui.select.up") {
            self.move_picker_selection(true);
            return false;
        }
        if self.keys.matches(data, "tui.select.down") {
            self.move_picker_selection(false);
            return false;
        }
        if self.keys.matches(data, "tui.input.tab") {
            self.accept_picker_tab();
            return false;
        }
        if self.keys.matches(data, "tui.select.confirm") {
            return self.confirm_picker();
        }
        true
    }

    pub(super) fn cancel_autocomplete(&mut self) {
        self.pending_request = None;
        self.running = None;
        self.picker = None;
    }

    fn is_picker_mouse_hit(&self, row_y: i64) -> bool {
        let picker_start = self.rendered_visible_lines as i64 + 2;
        self.picker.is_some()
            && row_y >= picker_start
            && row_y < picker_start + self.rendered_picker_height as i64
    }

    fn handle_picker_mouse(&mut self, event: &MouseEvent, padding_x: usize) -> Option<MouseResult> {
        let picker_start = self.rendered_visible_lines as i64 + 2;
        let local = MouseEvent {
            x: event.x - padding_x as i64,
            y: event.y - picker_start,
            width: event.width.saturating_sub(padding_x * 2).max(1),
            height: self.rendered_picker_height,
            ..*event
        };
        let mut events = Vec::new();
        let result = self.picker.as_mut()?.list.handle_mouse(&local, &mut events);
        for evt in events {
            if let SelectEvent::Selected(_) = evt
                && self.apply_selected()
            {
                self.cancel_autocomplete();
                self.changed();
            }
        }
        result.map(|res| MouseResult {
            focus: Some(true),
            ..res
        })
    }

    fn click_byte_column(&self, chunk: &str, target: usize, is_last: bool) -> usize {
        let mut column = 0;
        let mut target_index = chunk.len();
        let mut last_index = 0;
        for (idx, seg) in self.graphemes(chunk) {
            let next = column + visible_width(seg);
            last_index = idx;
            if target < next {
                target_index = idx;
                break;
            }
            column = next;
        }
        if !is_last && target_index == chunk.len() && !chunk.is_empty() {
            return last_index;
        }
        target_index
    }

    /// Handles mouse clicks on picker rows and text lines.
    pub fn handle_mouse(&mut self, event: &MouseEvent) -> Option<MouseResult> {
        let max_padding = event.width.saturating_sub(1) / 2;
        let padding_x = self.padding_x.min(max_padding);
        if self.is_picker_mouse_hit(event.y) {
            return self.handle_picker_mouse(event, padding_x);
        }
        if event.kind != MouseEventType::Click || event.button != MouseButton::Left {
            return None;
        }
        let focus = MouseResult {
            handled: Some(true),
            focus: Some(true),
            ..MouseResult::default()
        };
        if event.y <= 0 || event.y > self.rendered_visible_lines as i64 {
            return Some(focus);
        }

        let vls = self.build_visual_line_map(self.last_width);
        let index = self.scroll_offset + event.y as usize - 1;
        let Some(&visual) = vls.get(index) else {
            return Some(focus);
        };
        let line = self.lines[visual.logical].clone();
        let chunk = &line[visual.start..visual.start + visual.len];
        let target = (event.x - padding_x as i64).max(0) as usize;
        let is_last = index == vls.len() - 1 || vls[index + 1].logical != visual.logical;
        let target_index = self.click_byte_column(chunk, target, is_last);

        self.cursor_line = visual.logical;
        self.set_cursor_col(visual.start + target_index);
        self.last_action = None;
        self.exit_history_browsing();
        if self.picker.is_some() {
            self.update_autocomplete();
        }
        Some(focus)
    }
}
