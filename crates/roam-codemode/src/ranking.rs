//! Okapi BM25 tool discovery ranker matching upstream `packages/codemode/src/ranking.ts`.

use std::collections::{HashMap, HashSet};

const K1: f64 = 1.2;
const B: f64 = 0.75;
const NAME_WEIGHT: f64 = 3.0;
const NAMESPACE_WEIGHT: f64 = 0.6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchDocument {
    pub name: String,
    pub text: String,
    pub namespace_text: Option<String>,
}

/// Splits an identifier or prose string into lowercase alphanumeric terms,
/// splitting camelCase boundaries and punctuation/underscores.
pub fn tokenize_query(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;

    for ch in input.chars() {
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !current.is_empty() {
            tokens.push(std::mem::take(&mut current));
        }
        current.extend(ch.to_lowercase());
        prev_lower = ch.is_lowercase();
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn normalize_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

struct IndexedDoc<'a> {
    name: &'a str,
    local_name_terms: HashSet<String>,
    name_terms: HashSet<String>,
    text_counts: HashMap<String, usize>,
    text_length: usize,
    namespace_terms: HashSet<String>,
    exact_full: String,
    exact_local: String,
    order: usize,
}

impl<'a> IndexedDoc<'a> {
    fn from_doc(doc: &'a SearchDocument, order: usize) -> Self {
        let local = doc.name.rsplit("__").next().unwrap_or(&doc.name);
        let text_tokens = tokenize_query(&doc.text);
        let text_length = text_tokens.len();
        let mut text_counts: HashMap<String, usize> = HashMap::new();
        for tok in text_tokens {
            *text_counts.entry(tok).or_insert(0) += 1;
        }
        Self {
            name: &doc.name,
            local_name_terms: tokenize_query(local).into_iter().collect(),
            name_terms: tokenize_query(&doc.name).into_iter().collect(),
            text_counts,
            text_length,
            namespace_terms: doc
                .namespace_text
                .as_deref()
                .map_or_default(|s| tokenize_query(s).into_iter().collect()),
            exact_full: normalize_name(&doc.name),
            exact_local: normalize_name(local),
            order,
        }
    }

    fn contains_term(&self, term: &str) -> bool {
        self.name_terms.contains(term) || self.text_counts.contains_key(term) || self.namespace_terms.contains(term)
    }

    fn text_bm25(&self, term: &str, avg_len: f64) -> f64 {
        let Some(&count) = self.text_counts.get(term) else {
            return 0.0;
        };
        let tf = count as f64;
        tf * (K1 + 1.0) / (tf + K1 * (1.0 - B + B * (self.text_length as f64 / avg_len)))
    }

    fn term_score(&self, term: &str, term_idf: f64, avg_len: f64) -> Option<f64> {
        if !self.contains_term(term) {
            return None;
        }
        let name_part = if self.name_terms.contains(term) {
            NAME_WEIGHT
        } else {
            0.0
        };
        let ns_part = if self.namespace_terms.contains(term) {
            NAMESPACE_WEIGHT
        } else {
            0.0
        };
        Some(term_idf * (name_part + self.text_bm25(term, avg_len) + ns_part))
    }

    fn is_exact(&self, exact_query: &str) -> bool {
        !exact_query.is_empty() && (self.exact_full == exact_query || self.exact_local == exact_query)
    }
}

struct Bm25Index<'a> {
    docs: Vec<IndexedDoc<'a>>,
    avg_len: f64,
    idf: HashMap<String, f64>,
    full_name_bonus: f64,
}

impl<'a> Bm25Index<'a> {
    fn build(documents: &'a [SearchDocument], query_terms: &HashSet<String>) -> Self {
        let docs: Vec<IndexedDoc<'a>> = documents
            .iter()
            .enumerate()
            .map(|(i, d)| IndexedDoc::from_doc(d, i))
            .collect();
        let n = docs.len() as f64;
        let total_len: usize = docs.iter().map(|d| d.text_length).sum();
        let avg_len = if total_len == 0 { 1.0 } else { total_len as f64 / n };
        let idf: HashMap<String, f64> = query_terms
            .iter()
            .map(|term| {
                let freq = docs.iter().filter(|d| d.contains_term(term)).count() as f64;
                (term.clone(), (1.0 + (n - freq + 0.5) / (freq + 0.5)).ln())
            })
            .collect();
        let full_name_bonus = idf.values().sum();
        Self {
            docs,
            avg_len,
            idf,
            full_name_bonus,
        }
    }

    fn score_doc(&self, doc: &IndexedDoc<'a>, query_terms: &HashSet<String>) -> (usize, f64) {
        let mut covered = 0usize;
        let mut score = 0.0_f64;
        for (term, &term_idf) in &self.idf {
            if let Some(delta) = doc.term_score(term, term_idf, self.avg_len) {
                covered += 1;
                score += delta;
            }
        }
        if !doc.local_name_terms.is_empty() && doc.local_name_terms.iter().all(|t| query_terms.contains(t)) {
            score += self.full_name_bonus;
        }
        (covered, score)
    }
}

/// Ranks documents using Okapi BM25 (`k1 = 1.2`, `b = 0.75`) with coverage-first sorting,
/// exact-name priority, and full-local-name bonus, preserving document order on ties.
pub fn rank_documents(query: &str, documents: &[SearchDocument], limit: usize) -> Vec<String> {
    let query_terms: HashSet<String> = tokenize_query(query).into_iter().collect();
    if query_terms.is_empty() || documents.is_empty() || limit == 0 {
        return Vec::new();
    }
    let index = Bm25Index::build(documents, &query_terms);
    let exact_query = normalize_name(query);
    let mut matches: Vec<(&str, bool, usize, f64, usize)> = index
        .docs
        .iter()
        .filter_map(|doc| {
            let (covered, score) = index.score_doc(doc, &query_terms);
            (covered > 0).then_some((doc.name, doc.is_exact(&exact_query), covered, score, doc.order))
        })
        .collect();

    matches.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| b.2.cmp(&a.2))
            .then_with(|| b.3.total_cmp(&a.3))
            .then_with(|| a.4.cmp(&b.4))
    });
    matches.into_iter().take(limit).map(|m| m.0.to_owned()).collect()
}
