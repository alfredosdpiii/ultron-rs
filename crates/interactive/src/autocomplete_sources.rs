//! Extra autocomplete sources (ports of omp packages/tui/src/prompt/emoji-autocomplete.ts,
//! github-ref-autocomplete.ts and model-mention-autocomplete.ts).
//!
//! - Emoji: `:name` suggestions.
//!   The shortcode table `data/emojis.json` is omp's (built from gemoji), loaded once on first use.
//! - GitHub `#123` references: local PR/issue candidates; titles come from [`GhRefTitles`], whose network
//!   lookups run on its own thread, so suggestions never wait on `gh`.
//! - Model mentions: `@model` (trigger configurable; omp uses `^`) ranked by fuzzy match over ids and names.
//!
//! [`ChainProvider`] stacks providers: the first one with suggestions wins, so `@cla` offers models while `@src/`
//! falls through to file completion.

use std::collections::{HashMap, HashSet};
use proc_shim::command::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};

use tui::autocomplete::{AbortSignal, Autocomplete as AutocompleteProvider, AutocompleteItem, AutocompleteSuggestions, Completion, SuggestionsJob};
use tui::fuzzy::fuzzy_filter;
use tui::service::ServiceThread;

type Buckets = HashMap<String, Vec<(String, String)>>;

fn buckets() -> &'static Buckets {
    static B: OnceLock<Buckets> = OnceLock::new();
    B.get_or_init(|| {
        let mut map = HashMap::new();
        if let Ok(ultron_json::JsonValue::Object(obj)) = ultron_json::parse(include_str!("data/emojis.json")) {
            for (key, value) in obj {
                let mut pairs = Vec::new();
                if let Some(items) = value.as_array() {
                    for pair in items {
                        if let (Some(a), Some(b)) = (
                            pair.get_index(0).and_then(ultron_json::JsonValue::as_str),
                            pair.get_index(1).and_then(ultron_json::JsonValue::as_str),
                        ) {
                            pairs.push((a.to_string(), b.to_string()));
                        }
                    }
                }
                map.insert(key, pairs);
            }
        }
        map
    })
}

/// Longest first, so `:-)` wins over `:)`.
const EMOTICONS: &[(&str, &str)] = &[
    (":'-(", "😢"),
    (">:-(", "😠"),
    (":-)", "🙂"),
    (":-(", "🙁"),
    (":-D", "😃"),
    (":-P", "😛"),
    (":-p", "😛"),
    (":-O", "😮"),
    (":-o", "😮"),
    (":-|", "😐"),
    (":-/", "😕"),
    (":-\\", "😕"),
    (":-*", "😘"),
    (";-)", "😉"),
    (";-P", "😜"),
    (":')", "🥲"),
    (":'D", "😂"),
    (":'(", "😢"),
    ("</3", "💔"),
    (">:(", "😠"),
    ("B-)", "😎"),
    ("8-)", "😎"),
    ("o.O", "😳"),
    ("O.o", "😳"),
    (":)", "🙂"),
    (":(", "🙁"),
    (":D", "😃"),
    (":P", "😛"),
    (":p", "😛"),
    (":O", "😮"),
    (":o", "😮"),
    (":|", "😐"),
    (":/", "😕"),
    (":\\", "😕"),
    (":*", "😘"),
    (";)", "😉"),
    (":3", "😺"),
    ("<3", "❤️"),
    ("xD", "😆"),
    ("XD", "😆"),
    ("B)", "😎"),
    ("8)", "😎"),
];

const MAX_EMOJI_SUGGESTIONS: usize = 12;

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-')
}

fn has_left_boundary(text: &str, idx: usize) -> bool {
    idx == 0
        || matches!(
            text.as_bytes()[idx - 1],
            b' ' | b'\t' | b'\n' | b'\r' | b'(' | b'[' | b'{' | b'>'
        )
}

fn emoji_name_before_cursor(text_before: &str) -> Option<&str> {
    let b = text_before.as_bytes();
    let mut i = b.len();
    while i > 0 && is_name_byte(b[i - 1]) {
        i -= 1;
    }
    if i == 0 || b[i - 1] != b':' || !has_left_boundary(text_before, i - 1) {
        return None;
    }
    let name = &text_before[i..];
    (!name.is_empty()).then_some(name)
}

fn push_emoticon_suggestions(items: &mut Vec<AutocompleteItem>, query: &str) {
    let wanted = format!(":{query}");
    for (pattern, ch) in EMOTICONS {
        if items.len() >= MAX_EMOJI_SUGGESTIONS {
            break;
        }
        if pattern
            .as_bytes()
            .get(..wanted.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(wanted.as_bytes()))
        {
            items.push(AutocompleteItem {
                value: (*ch).to_string(),
                label: format!("{ch}  {pattern}"),
                description: None,
            });
        }
    }
}

fn push_shortcode_suggestions(items: &mut Vec<AutocompleteItem>, query: &str) {
    let Some(bucket) = buckets().get(&query[..1]) else {
        return;
    };
    let start = bucket.partition_point(|(n, _)| n.as_str() < query);
    for (n, ch) in &bucket[start..] {
        if items.len() >= MAX_EMOJI_SUGGESTIONS || !n.starts_with(query) {
            break;
        }
        items.push(AutocompleteItem {
            value: ch.clone(),
            label: format!("{ch}  :{n}:"),
            description: None,
        });
    }
}

/// `:name` suggestions for the text before the cursor (emoticons first, then shortcodes), at most 12.
pub fn emoji_suggestions(text_before: &str) -> Option<AutocompleteSuggestions> {
    let name = emoji_name_before_cursor(text_before)?;
    let query = name.to_lowercase();
    let mut items = Vec::new();
    push_emoticon_suggestions(&mut items, &query);
    push_shortcode_suggestions(&mut items, &query);
    (!items.is_empty()).then(|| AutocompleteSuggestions {
        items,
        prefix: format!(":{name}"),
    })
}

fn line_before(lines: &[String], line: usize, col: usize) -> &str {
    lines.get(line).map_or("", |l| &l[..col.min(l.len())])
}

fn replace_prefix(lines: &[String], line: usize, col: usize, prefix_start: usize, insert: &str) -> Completion {
    let current = lines.get(line).map_or("", String::as_str);
    let mut new_lines = lines.to_vec();
    if let Some(l) = new_lines.get_mut(line) {
        *l = format!("{}{insert}{}", &current[..prefix_start], &current[col..]);
    }
    Completion {
        lines: new_lines,
        cursor_line: line,
        cursor_col: prefix_start + insert.len(),
    }
}

/// `:` emoji completion.
pub struct EmojiProvider;

impl AutocompleteProvider for EmojiProvider {
    fn trigger_characters(&self) -> Vec<String> {
        vec![":".into()]
    }
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        _force: bool,
    ) -> Option<AutocompleteSuggestions> {
        emoji_suggestions(line_before(lines, line, col))
    }
    fn apply_completion(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> Completion {
        replace_prefix(lines, line, col, col.saturating_sub(prefix.len()), &item.value)
    }
}

/// Which kind a `#123` reference names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RefKind {
    Pr,
    Issue,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GithubRefContext {
    /// Text replaced on accept: `#3164`, or `pr #3164`.
    pub prefix: String,
    pub qualifier: Option<RefKind>,
    pub number: String,
}

fn is_github_ref_boundary(text_before: &str, i: usize) -> bool {
    i == 0
        || text_before[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_whitespace() || "\"'`(<=".contains(c))
}

fn qualified_github_ref(text_before: &str, hash: usize, number: &str) -> Option<GithubRefContext> {
    let before = &text_before[..hash];
    let ws = before.len() - before.trim_end().len();
    if ws == 0 {
        return None;
    }
    let word_end = hash - ws;
    let word_start = before[..word_end]
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_ascii_alphabetic())
        .last()
        .map_or(word_end, |(i, _)| i);
    let qualifier = match before[word_start..word_end].to_ascii_lowercase().as_str() {
        "pr" | "pull" => Some(RefKind::Pr),
        "issue" => Some(RefKind::Issue),
        _ => None,
    }?;
    is_github_ref_boundary(text_before, word_start).then(|| GithubRefContext {
        prefix: text_before[word_start..].to_string(),
        qualifier: Some(qualifier),
        number: number.to_string(),
    })
}

/// A standalone `#N` token (optionally `pr`/`pull`/`issue` before it) ending at the cursor.
pub fn github_ref_context(text_before: &str) -> Option<GithubRefContext> {
    let digits = text_before.len() - text_before.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let num_start = text_before.len() - digits;
    let number = &text_before[num_start..];
    if digits == 0 || number.starts_with('0') || !text_before[..num_start].ends_with('#') {
        return None;
    }
    let hash = num_start - 1;
    if let Some(qualified) = qualified_github_ref(text_before, hash, number) {
        return Some(qualified);
    }
    is_github_ref_boundary(text_before, hash).then(|| GithubRefContext {
        prefix: format!("#{number}"),
        qualifier: None,
        number: number.to_string(),
    })
}

type TitleCache = Arc<Mutex<HashMap<(RefKind, u64), Option<String>>>>;

/// Titles for references from `gh {pr|issue} view N --json title`, fetched on a worker thread off the paint path.
pub struct GhRefTitles {
    cache: TitleCache,
    asked: Mutex<HashSet<(RefKind, u64)>>,
    thread: ServiceThread<(RefKind, u64)>,
}

impl GhRefTitles {
    /// `lookup` does the network call (the default runs `gh` in `cwd`); `on_update` runs after each answer.
    pub fn spawn(
        lookup: impl Fn(RefKind, u64) -> Option<String> + Send + 'static,
        on_update: impl Fn() + Send + 'static,
    ) -> std::io::Result<Self> {
        let cache: TitleCache = Arc::default();
        let shared = Arc::clone(&cache);
        let thread = ServiceThread::spawn("gh-ref-titles", move |jobs| {
            for (kind, n) in jobs {
                let title = lookup(kind, n);
                shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert((kind, n), title);
                on_update();
            }
        })?;
        Ok(Self {
            cache,
            asked: Mutex::default(),
            thread,
        })
    }

    /// `gh` in `cwd`.
    pub fn gh(cwd: std::path::PathBuf, on_update: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        Self::spawn(
            move |kind, n| {
                let sub = if kind == RefKind::Pr { "pr" } else { "issue" };
                let out = Command::new("gh")
                    .args([sub, "view", &n.to_string(), "--json", "title", "--jq", ".title"])
                    .current_dir(&cwd)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())?;
                let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
                (!t.is_empty()).then_some(t)
            },
            on_update,
        )
    }
}

impl GhRefTitles {
    /// The cached title, if any; never blocks.
    fn title(&self, kind: RefKind, number: u64) -> Option<String> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(kind, number))
            .cloned()
            .flatten()
    }
    /// Ask for a title in the background, once per reference.
    fn request(&self, kind: RefKind, number: u64) {
        if self
            .asked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((kind, number))
        {
            self.thread.send((kind, number));
        }
    }
}

/// Suggestions for a `#N` token: PR and Issue candidates (or the named kind), titled when known.
pub fn github_ref_suggestions(text_before: &str, titles: Option<&GhRefTitles>) -> Option<AutocompleteSuggestions> {
    let ctx = github_ref_context(text_before)?;
    let kinds: Vec<RefKind> = match ctx.qualifier {
        Some(k) => vec![k],
        None => vec![RefKind::Pr, RefKind::Issue],
    };
    let n: u64 = ctx.number.parse().ok()?;
    let items = kinds
        .into_iter()
        .map(|kind| {
            let (scheme, label, desc) = match kind {
                RefKind::Pr => ("pr", "PR", "GitHub pull request"),
                RefKind::Issue => ("issue", "Issue", "GitHub issue"),
            };
            let title = titles.and_then(|t| {
                t.request(kind, n);
                t.title(kind, n)
            });
            AutocompleteItem {
                value: format!("{scheme}://{}", ctx.number),
                label: format!("{label} #{}", ctx.number),
                description: Some(title.unwrap_or_else(|| desc.to_string())),
            }
        })
        .collect();
    Some(AutocompleteSuggestions {
        items,
        prefix: ctx.prefix,
    })
}

/// `#N` completion; accepting inserts the reference (`pr://N`) and a space.
pub struct GithubRefProvider {
    pub titles: Option<GhRefTitles>,
}

impl AutocompleteProvider for GithubRefProvider {
    fn trigger_characters(&self) -> Vec<String> {
        vec!["#".into()]
    }
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        _force: bool,
    ) -> Option<AutocompleteSuggestions> {
        github_ref_suggestions(line_before(lines, line, col), self.titles.as_ref())
    }
    fn apply_completion(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> Completion {
        replace_prefix(
            lines,
            line,
            col,
            col.saturating_sub(prefix.len()),
            &format!("{} ", item.value),
        )
    }
}

/// A model offered for mention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionModel {
    /// Canonical selector, e.g. `anthropic/claude-sonnet-4-5`.
    pub selector: String,
    pub name: String,
}

/// The whitespace-delimited mention token ending at the cursor (`@cla`), if any.
pub fn mention_prefix(text_before: &str, trigger: char) -> Option<&str> {
    let start = text_before
        .rfind(char::is_whitespace)
        .map_or(0, |i| i + text_before[i..].chars().next().map_or(1, char::len_utf8));
    let token = &text_before[start..];
    token.starts_with(trigger).then_some(token)
}

const MAX_MODEL_SUGGESTIONS: usize = 20;

/// `@model` completion over a fixed model list. Only answers when a model matches, so other `@` uses fall through.
pub struct ModelMentionProvider {
    pub models: Vec<MentionModel>,
    pub trigger: char,
}

impl AutocompleteProvider for ModelMentionProvider {
    fn trigger_characters(&self) -> Vec<String> {
        vec![self.trigger.to_string()]
    }
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        _force: bool,
    ) -> Option<AutocompleteSuggestions> {
        let prefix = mention_prefix(line_before(lines, line, col), self.trigger)?;
        let query = &prefix[self.trigger.len_utf8()..];
        if query.is_empty() {
            return None;
        }
        let q = query.to_lowercase();
        let text = |m: &MentionModel| format!("{} {}", m.selector, m.name);
        let tier = |m: &MentionModel| {
            if m.selector.to_lowercase().contains(&q) {
                0
            } else if m.name.to_lowercase().contains(&q) {
                1
            } else {
                2
            }
        };
        let mut ranked = fuzzy_filter(&self.models, query, text);
        ranked.sort_by_key(tier);
        let items: Vec<AutocompleteItem> = ranked
            .into_iter()
            .take(MAX_MODEL_SUGGESTIONS)
            .map(|m| AutocompleteItem {
                value: m.selector.clone(),
                label: m.selector,
                description: Some(m.name.replace('"', "")),
            })
            .collect();
        (!items.is_empty()).then(|| AutocompleteSuggestions {
            items,
            prefix: prefix.to_string(),
        })
    }
    fn apply_completion(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> Completion {
        let live = mention_prefix(line_before(lines, line, col), self.trigger).unwrap_or(prefix);
        let start = col.saturating_sub(live.len());
        replace_prefix(lines, line, col, start, &format!("{}{} ", self.trigger, item.value))
    }
}

/// Providers tried in order; the first with suggestions answers and applies its own completions.
pub struct ChainProvider {
    pub providers: Vec<Box<dyn AutocompleteProvider>>,
    /// Index of the provider that produced the last suggestions.
    last: std::cell::Cell<usize>,
}

impl ChainProvider {
    pub fn new(providers: Vec<Box<dyn AutocompleteProvider>>) -> Self {
        Self {
            providers,
            last: std::cell::Cell::new(0),
        }
    }
}

impl AutocompleteProvider for ChainProvider {
    fn trigger_characters(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for c in self.providers.iter().flat_map(|p| p.trigger_characters()) {
            if !all.contains(&c) {
                all.push(c);
            }
        }
        all
    }
    fn get_suggestions(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        force: bool,
    ) -> Option<AutocompleteSuggestions> {
        self.providers.iter().enumerate().find_map(|(i, p)| {
            let s = p.get_suggestions(lines, line, col, force)?;
            self.last.set(i);
            Some(s)
        })
    }
    /// The first provider with an answer, as in `get_suggestions`. A background answer from the last provider goes
    /// off the UI thread; one from an earlier provider is waited for here, since a miss falls through to the rest.
    fn suggestions_job(&self, lines: &[String], line: usize, col: usize, force: bool) -> SuggestionsJob {
        let last = self.providers.len().saturating_sub(1);
        for (i, p) in self.providers.iter().enumerate() {
            let answer = match p.suggestions_job(lines, line, col, force) {
                SuggestionsJob::Background(job) if i == last => {
                    self.last.set(i);
                    return SuggestionsJob::Background(job);
                }
                SuggestionsJob::Background(job) => job(&AbortSignal::default()),
                SuggestionsJob::Ready(answer) => answer,
            };
            if let Some(s) = answer {
                self.last.set(i);
                return SuggestionsJob::Ready(Some(s));
            }
        }
        SuggestionsJob::Ready(None)
    }
    fn apply_completion(
        &self,
        lines: &[String],
        line: usize,
        col: usize,
        item: &AutocompleteItem,
        prefix: &str,
    ) -> Completion {
        let i = self.last.get().min(self.providers.len().saturating_sub(1));
        match self.providers.get(i) {
            Some(p) => p.apply_completion(lines, line, col, item, prefix),
            None => tui::autocomplete::apply_completion(lines, line, col, item, prefix),
        }
    }
    fn should_trigger_file_completion(&self, lines: &[String], line: usize, col: usize) -> bool {
        self.providers
            .iter()
            .any(|p| p.should_trigger_file_completion(lines, line, col))
    }
}
