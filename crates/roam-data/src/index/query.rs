use super::types::{BranchInfo, DEFAULT_SNIPPET_CHARS, IndexableEntry, SearchIndexError};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryTerm {
    Word(String),
    Prefix(String),
    Phrase(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedQuery {
    pub raw: String,
    pub terms: Vec<QueryTerm>,
}

pub fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
    )
}

pub fn is_symbol_or_emoji(c: char) -> bool {
    let cp = c as u32;
    !c.is_alphanumeric() && !c.is_whitespace() && !c.is_ascii_punctuation() && cp >= 0x2000
}

pub fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() && !is_cjk(c)
}

/// Builds auxiliary FTS5 tokens for CJK n-grams and emoji/symbol codepoints so FTS5 narrows
/// non-Latin/symbol queries in O(log N) while keeping full-scan parity.
pub fn build_extra_tokens(content_lower: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = content_lower.chars().collect();
    let mut seen: HashSet<String> = HashSet::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if is_cjk(ch) {
            let uni = format!("cu_{:x}", ch as u32);
            if seen.insert(uni.clone()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&uni);
            }
            if let Some(&next) = chars.get(idx + 1)
                && is_cjk(next)
            {
                let bi = format!("cb_{:x}_{:x}", ch as u32, next as u32);
                if seen.insert(bi.clone()) {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    out.push_str(&bi);
                }
            }
        } else if is_symbol_or_emoji(ch) {
            let emo = format!("em_{:x}", ch as u32);
            if seen.insert(emo.clone()) {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&emo);
            }
        }
    }
    out
}

pub fn parse_query(raw: &str) -> Result<ParsedQuery, SearchIndexError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SearchIndexError::InvalidQuery(
            "search query must not be empty".to_owned(),
        ));
    }
    let mut terms = Vec::new();
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] == '"' {
            i += 1;
            let start = i;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            let phrase: String = chars[start..i].iter().collect();
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            let lowered = phrase.trim().to_lowercase();
            if !lowered.is_empty() {
                terms.push(QueryTerm::Phrase(lowered));
            }
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let token: String = chars[start..i].iter().collect();
        let lowered = token.to_lowercase();
        if lowered.is_empty() {
            continue;
        }
        if let Some(prefix_body) = lowered.strip_suffix('*')
            && !prefix_body.is_empty()
            && prefix_body.chars().all(is_word_char)
        {
            terms.push(QueryTerm::Prefix(prefix_body.to_owned()));
        } else if lowered.chars().all(is_word_char) {
            terms.push(QueryTerm::Word(lowered));
        } else {
            terms.push(QueryTerm::Phrase(lowered));
        }
    }

    if terms.is_empty() {
        return Err(SearchIndexError::InvalidQuery(
            "search query contains no searchable terms".to_owned(),
        ));
    }
    Ok(ParsedQuery {
        raw: trimmed.to_owned(),
        terms,
    })
}

impl ParsedQuery {
    /// True when every term is a plain Unicode word or prefix whose semantics match SQLite FTS5
    /// `unicode61 remove_diacritics 0` exactly without needing Rust post-filtering.
    pub fn is_pure_fts_exact(&self) -> bool {
        self.terms.iter().all(|t| match t {
            QueryTerm::Word(w) | QueryTerm::Prefix(w) => !w.is_empty() && w.chars().all(is_word_char),
            QueryTerm::Phrase(_) => false,
        })
    }

    /// Builds an FTS5 MATCH expression that is a sound superset of `matches_text` (no false
    /// negatives). Returns `None` only if the query contains solely ASCII punctuation.
    pub fn to_fts_match(&self) -> Option<String> {
        let mut clauses: Vec<String> = Vec::new();
        for term in &self.terms {
            match term {
                QueryTerm::Word(w) => {
                    clauses.push(format!("content : \"{}\"", escape_fts_string(w)));
                }
                QueryTerm::Prefix(p) => {
                    clauses.push(format!("content : \"{}\"*", escape_fts_string(p)));
                }
                QueryTerm::Phrase(ph) => {
                    let word_parts = extract_word_tokens(ph);
                    if word_parts.len() == 1 {
                        clauses.push(format!("content : \"{}\"", escape_fts_string(&word_parts[0])));
                    } else if word_parts.len() > 1 {
                        let joined = word_parts
                            .iter()
                            .map(|w| escape_fts_string(w))
                            .collect::<Vec<_>>()
                            .join(" ");
                        clauses.push(format!("content : \"{joined}\""));
                    }
                    let ph_chars: Vec<char> = ph.chars().collect();
                    let mut cjk_run: Vec<char> = Vec::new();
                    for &ch in &ph_chars {
                        if is_cjk(ch) {
                            cjk_run.push(ch);
                        } else {
                            push_cjk_clauses(&cjk_run, &mut clauses);
                            cjk_run.clear();
                            if is_symbol_or_emoji(ch) {
                                clauses.push(format!("extra_tokens : \"em_{:x}\"", ch as u32));
                            }
                        }
                    }
                    push_cjk_clauses(&cjk_run, &mut clauses);
                }
            }
        }
        if clauses.is_empty() {
            None
        } else {
            Some(clauses.join(" AND "))
        }
    }

    pub fn matches_text(&self, content_lower: &str) -> bool {
        let mut words_cache: Option<Vec<&str>> = None;
        for term in &self.terms {
            match term {
                QueryTerm::Word(w) => {
                    let words = words_cache.get_or_insert_with(|| split_word_slices(content_lower));
                    if !words.contains(&w.as_str()) {
                        return false;
                    }
                }
                QueryTerm::Prefix(p) => {
                    let words = words_cache.get_or_insert_with(|| split_word_slices(content_lower));
                    if !words.iter().any(|tok| tok.starts_with(p.as_str())) {
                        return false;
                    }
                }
                QueryTerm::Phrase(ph) => {
                    if !content_lower.contains(ph.as_str()) {
                        return false;
                    }
                }
            }
        }
        true
    }
}

fn push_cjk_clauses(run: &[char], clauses: &mut Vec<String>) {
    if run.len() == 1 {
        clauses.push(format!("extra_tokens : \"cu_{:x}\"", run[0] as u32));
    } else if run.len() >= 2 {
        for pair in run.windows(2) {
            clauses.push(format!(
                "extra_tokens : \"cb_{:x}_{:x}\"",
                pair[0] as u32, pair[1] as u32
            ));
        }
    }
}

fn escape_fts_string(s: &str) -> String {
    s.replace('"', "\"\"")
}

pub fn extract_word_tokens(lower: &str) -> Vec<String> {
    split_word_slices(lower).into_iter().map(str::to_owned).collect()
}

pub fn split_word_slices(lower: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in lower.char_indices() {
        if is_word_char(ch) {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            tokens.push(&lower[s..idx]);
        }
    }
    if let Some(s) = start {
        tokens.push(&lower[s..]);
    }
    tokens
}

/// Computes the set of `(branch_id -> max_visible_seq)` representing the active lineage of
/// `target_branch_id`. An entry on `branch_id` is visible iff `branch_id` is in the map and
/// `entry.seq <= max_visible_seq`.
pub fn compute_branch_lineage(branches: &[BranchInfo], target_branch_id: &str) -> BTreeMap<String, u64> {
    let by_id: HashMap<&str, &BranchInfo> = branches.iter().map(|b| (b.id.as_str(), b)).collect();
    let mut lineage: BTreeMap<String, u64> = BTreeMap::new();
    let mut visited: HashSet<String> = HashSet::new();

    let mut current = target_branch_id.to_owned();
    let mut current_cap = u64::MAX;

    while visited.insert(current.clone()) {
        lineage
            .entry(current.clone())
            .and_modify(|existing| *existing = (*existing).max(current_cap))
            .or_insert(current_cap);
        let Some(info) = by_id.get(current.as_str()) else {
            break;
        };
        let Some(parent) = info.parent_branch_id.as_deref() else {
            break;
        };
        current_cap = current_cap.min(info.fork_seq);
        current = parent.to_owned();
    }
    lineage
}

pub fn entry_on_lineage(entry: &IndexableEntry, lineage: &BTreeMap<String, u64>) -> bool {
    lineage
        .get(&entry.branch_id)
        .is_some_and(|&max_seq| entry.seq <= max_seq)
}

/// Deterministic, UTF-8 char-boundary safe snippet extractor shared by indexed search and full scan.
pub fn extract_snippet(content: &str, parsed: &ParsedQuery, max_chars: usize) -> String {
    let budget = if max_chars == 0 {
        DEFAULT_SNIPPET_CHARS
    } else {
        max_chars
    };
    let clean = content.replace(['\r', '\n'], " ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.is_empty() {
        return String::new();
    }

    let lower_chars: Vec<char> = clean.to_lowercase().chars().collect();
    let match_span = find_first_match_char_span(&lower_chars, parsed);

    if let Some((m_start, m_end)) = match_span {
        let context_before = budget / 3;
        let win_start = m_start.saturating_sub(context_before);
        let win_end = (win_start + budget).min(chars.len());
        let adjusted_start = if win_end == chars.len() {
            chars.len().saturating_sub(budget)
        } else {
            win_start
        };
        let mut snippet = String::new();
        if adjusted_start > 0 {
            snippet.push_str("...");
        }
        let hl_start = m_start.clamp(adjusted_start, win_end);
        let hl_end = m_end.clamp(hl_start, win_end);
        for &c in &chars[adjusted_start..hl_start] {
            snippet.push(c);
        }
        if hl_end > hl_start {
            snippet.push_str("[[");
            for &c in &chars[hl_start..hl_end] {
                snippet.push(c);
            }
            snippet.push_str("]]");
        }
        for &c in &chars[hl_end..win_end] {
            snippet.push(c);
        }
        if win_end < chars.len() {
            snippet.push_str("...");
        }
        snippet
    } else {
        let end = budget.min(chars.len());
        let mut snippet: String = chars[..end].iter().collect();
        if end < chars.len() {
            snippet.push_str("...");
        }
        snippet
    }
}

fn find_first_match_char_span(lower_chars: &[char], parsed: &ParsedQuery) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    for term in &parsed.terms {
        let needle: Vec<char> = match term {
            QueryTerm::Word(w) | QueryTerm::Prefix(w) | QueryTerm::Phrase(w) => w.chars().collect(),
        };
        if needle.is_empty() || needle.len() > lower_chars.len() {
            continue;
        }
        for i in 0..=(lower_chars.len() - needle.len()) {
            if lower_chars[i..i + needle.len()] == needle[..] {
                let boundary_ok = match term {
                    QueryTerm::Word(_) => {
                        let left_ok = i == 0 || !is_word_char(lower_chars[i - 1]);
                        let right_ok =
                            i + needle.len() == lower_chars.len() || !is_word_char(lower_chars[i + needle.len()]);
                        left_ok && right_ok
                    }
                    QueryTerm::Prefix(_) => i == 0 || !is_word_char(lower_chars[i - 1]),
                    QueryTerm::Phrase(_) => true,
                };
                if boundary_ok {
                    let span = (i, i + needle.len());
                    if best.is_none_or(|b| span.0 < b.0) {
                        best = Some(span);
                    }
                    break;
                }
            }
        }
    }
    best
}

/// Derives up to `max_suggestions` deterministic query suggestions strictly from authorized
/// candidate contents (never reading unauthorized sessions).
pub fn derive_authorized_suggestions(
    authorized_contents: &[&str],
    parsed: &ParsedQuery,
    max_suggestions: usize,
) -> Vec<String> {
    if max_suggestions == 0 {
        return Vec::new();
    }
    let query_words: BTreeSet<String> = parsed
        .terms
        .iter()
        .filter_map(|t| match t {
            QueryTerm::Word(w) | QueryTerm::Prefix(w) => Some(w.clone()),
            QueryTerm::Phrase(p) => extract_word_tokens(p).into_iter().next(),
        })
        .collect();
    if query_words.is_empty() {
        return Vec::new();
    }
    let mut freq: BTreeMap<String, usize> = BTreeMap::new();
    for &content in authorized_contents {
        let lower = content.to_lowercase();
        for tok in split_word_slices(&lower) {
            if tok.len() < 3 || query_words.contains(tok) {
                continue;
            }
            if query_words.iter().any(|qw| tok.starts_with(qw.as_str())) {
                *freq.entry(tok.to_owned()).or_insert(0) += 1;
            }
        }
    }
    let mut ranked: Vec<(String, usize)> = freq.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().take(max_suggestions).map(|(w, _)| w).collect()
}
