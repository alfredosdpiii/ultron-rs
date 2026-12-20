//! Fuzzy matching and multi-token filtering. Lower scores are better matches.

/// Result of matching a query against a text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FuzzyMatch {
    pub matches: bool,
    pub score: f64,
}

const NO_MATCH: FuzzyMatch = FuzzyMatch {
    matches: false,
    score: 0.0,
};

fn is_boundary(text: &[u16], pos: usize) -> bool {
    if pos == 0 {
        return true;
    }
    let prev = text[pos - 1];
    char::from_u32(u32::from(prev))
        .is_some_and(|ch| ch.is_whitespace() || "-_./:".contains(ch))
}

fn match_query(query: &[u16], text: &[u16]) -> FuzzyMatch {
    if query.is_empty() {
        return FuzzyMatch {
            matches: true,
            score: 0.0,
        };
    }
    if query.len() > text.len() {
        return NO_MATCH;
    }
    let mut score = 0.0;
    let mut last: i64 = -1;
    let mut consecutive = 0i64;
    for &unit in query {
        let from = (last + 1) as usize;
        let Some(off) = text[from.min(text.len())..]
            .iter()
            .position(|&candidate| candidate == unit)
        else {
            return NO_MATCH;
        };
        let pos = (from + off) as i64;
        if last == pos - 1 {
            consecutive += 1;
            score -= (consecutive * 5) as f64;
        } else {
            consecutive = 0;
            if last >= 0 {
                score += ((pos - last - 1) * 2) as f64;
            }
        }
        if is_boundary(text, pos as usize) {
            score -= 10.0;
        }
        score += pos as f64 * 0.1;
        last = pos;
    }
    if query == text {
        score -= 100.0;
    }
    FuzzyMatch {
        matches: true,
        score,
    }
}

fn swap_alnum(query: &str) -> Option<String> {
    let starts_digit = query.starts_with(|ch: char| ch.is_ascii_digit());
    let split = query.find(|ch: char| ch.is_ascii_digit() != starts_digit)?;
    let (head, tail) = query.split_at(split);
    let is_letters = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase());
    let is_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let swappable =
        (is_letters(head) && is_digits(tail)) || (is_digits(head) && is_letters(tail));
    swappable.then(|| format!("{tail}{head}"))
}

/// Match `query` against `text` (case-insensitive); `abc12` also tries `12abc`.
pub fn fuzzy_match(query: &str, text: &str) -> FuzzyMatch {
    let lower_query = query.to_lowercase();
    let text_units: Vec<u16> = text.to_lowercase().encode_utf16().collect();
    let query_units: Vec<u16> = lower_query.encode_utf16().collect();
    let primary = match_query(&query_units, &text_units);
    if primary.matches {
        return primary;
    }
    let Some(swapped) = swap_alnum(&lower_query) else {
        return primary;
    };
    let swapped_units: Vec<u16> = swapped.encode_utf16().collect();
    let matched = match_query(&swapped_units, &text_units);
    if matched.matches {
        FuzzyMatch {
            matches: true,
            score: matched.score + 5.0,
        }
    } else {
        primary
    }
}

/// Keep items matching every whitespace- or `/`-separated token, best total score first (stable).
pub fn fuzzy_filter<T: Clone>(
    items: &[T],
    query: &str,
    get_text: impl Fn(&T) -> String,
) -> Vec<T> {
    let tokens: Vec<&str> = query
        .split(|ch: char| ch.is_whitespace() || ch == '/')
        .filter(|token| !token.is_empty())
        .collect();
    if tokens.is_empty() {
        return items.to_vec();
    }
    let mut scored: Vec<(f64, &T)> = items
        .iter()
        .filter_map(|item| {
            let text = get_text(item);
            let mut total = 0.0;
            for token in &tokens {
                let matched = fuzzy_match(token, &text);
                if !matched.matches {
                    return None;
                }
                total += matched.score;
            }
            Some((total, item))
        })
        .collect();
    scored.sort_by(|left, right| left.0.total_cmp(&right.0));
    scored.into_iter().map(|(_, item)| item.clone()).collect()
}
