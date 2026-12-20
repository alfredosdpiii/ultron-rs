use std::path::Path;

use crate::model::Provenance;
use crate::review::git::file_commit_history;
use crate::review::types::{
    AelRevisionStatus, ReviewCitation, ReviewCommit, ReviewFileDiff, ReviewQuestionAnswer,
    ReviewStory, ReviewStoryDetail,
};

const INTENT_TERMS: &[&str] = &["why", "intent", "history", "commit", "purpose"];
const CALLER_TERMS: &[&str] = &["call", "caller", "impact", "blast", "who uses", "where used"];
const FAILURE_TERMS: &[&str] = &["fail", "error", "throw", "catch", "risk", "effect"];
const VERIFY_TERMS: &[&str] = &["test", "ael", "spec", "invariant", "rule", "cover", "policy"];

struct QaAcc {
    summary: Vec<String>,
    citations: Vec<ReviewCitation>,
    gaps: Vec<String>,
}

/// Answers a reviewer question using strictly local story evidence, diff hunks, and git history.
pub fn answer_review_question(
    repo_root: &Path,
    head_sha: &str,
    story: &ReviewStory,
    detail: &ReviewStoryDetail,
    file_path: Option<&str>,
    question: &str,
) -> ReviewQuestionAnswer {
    let trimmed = question.trim();
    if trimmed.is_empty() {
        return ReviewQuestionAnswer {
            question: String::new(),
            answer:
                "Enter a question about intent, callers, failures, tests, AEL specs, or a changed symbol."
                    .to_string(),
            citations: Vec::new(),
            gaps: Vec::new(),
        };
    }
    let lower = trimmed.to_ascii_lowercase();
    let mut acc = QaAcc {
        summary: Vec::new(),
        citations: Vec::new(),
        gaps: Vec::new(),
    };
    if contains_any(&lower, INTENT_TERMS) {
        collect_intent(repo_root, head_sha, story, file_path, &mut acc);
    }
    if contains_any(&lower, CALLER_TERMS) {
        collect_callers(detail, &mut acc);
    }
    if contains_any(&lower, FAILURE_TERMS) {
        collect_failures(detail, &mut acc);
    }
    if contains_any(&lower, VERIFY_TERMS) {
        collect_tests_and_ael(detail, &mut acc);
    }
    if acc.citations.is_empty() {
        collect_keyword_matches(story, detail, &lower, &mut acc);
    }
    finalize_answer(trimmed, acc)
}

fn finalize_answer(trimmed: &str, mut acc: QaAcc) -> ReviewQuestionAnswer {
    if acc.citations.is_empty() {
        acc.gaps.push(format!(
            concat!(
                "No local diff hunk, commit message, caller, test, or AEL binding ",
                "matched `{trimmed}` in this story."
            ),
            trimmed = trimmed,
        ));
        return ReviewQuestionAnswer {
            question: trimmed.to_string(),
            answer:
                "No grounded local evidence in the active story directly answers that question."
                    .to_string(),
            citations: acc.citations,
            gaps: acc.gaps,
        };
    }
    acc.citations.truncate(12);
    ReviewQuestionAnswer {
        question: trimmed.to_string(),
        answer: acc.summary.join(" "),
        citations: acc.citations,
        gaps: acc.gaps,
    }
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn commit_citation(commit: &ReviewCommit) -> ReviewCitation {
    let first_line = commit.body.lines().next().unwrap_or("");
    let snippet = if first_line.is_empty() {
        commit.subject.clone()
    } else {
        format!("{} — {first_line}", commit.subject)
    };
    ReviewCitation {
        kind: "commit".to_string(),
        label: format!("Commit {}", commit.short_sha),
        file: commit.files.first().cloned(),
        line: None,
        commit_sha: Some(commit.short_sha.clone()),
        snippet,
        provenance: Provenance::Declared,
    }
}

fn collect_intent(
    repo_root: &Path,
    head_sha: &str,
    story: &ReviewStory,
    file_path: Option<&str>,
    acc: &mut QaAcc,
) {
    if story.commits.is_empty() {
        acc.summary
            .push(format!("Local working-tree change: {}", story.intent));
    } else {
        acc.summary.push(format!(
            "Intent from {} ({} commit(s)): {}",
            story.intent_source,
            story.commits.len(),
            story.title
        ));
        acc.citations
            .extend(story.commits.iter().take(4).map(commit_citation));
    }
    if let Some(rel) = file_path {
        for (sha, subj) in file_commit_history(repo_root, head_sha, rel, 4) {
            acc.citations.push(ReviewCitation {
                kind: "history".to_string(),
                label: format!("File history {sha}"),
                file: Some(rel.to_string()),
                line: None,
                commit_sha: Some(sha),
                snippet: subj,
                provenance: Provenance::Observed,
            });
        }
    }
}

fn collect_callers(detail: &ReviewStoryDetail, acc: &mut QaAcc) {
    if detail.trace_edges.is_empty() {
        acc.gaps.push(
            "No static callers or callees resolved for this story's changed symbols.".to_string(),
        );
        return;
    }
    acc.summary.push(format!(
        "Found {} connected trace edge(s) across changed symbols.",
        detail.trace_edges.len()
    ));
    for edge in detail.trace_edges.iter().take(6) {
        acc.citations.push(ReviewCitation {
            kind: "trace".to_string(),
            label: format!("{} -> {}", edge.source_symbol, edge.target_symbol),
            file: Some(edge.source_file.clone()),
            line: Some(edge.source_line),
            commit_sha: None,
            snippet: edge.source_detail.clone(),
            provenance: edge.provenance,
        });
    }
}

fn collect_failures(detail: &ReviewStoryDetail, acc: &mut QaAcc) {
    if detail.effect_deltas.is_empty() {
        acc.gaps.push(
            "No side-effect or failure-path deltas detected in the loaded diff hunks.".to_string(),
        );
        return;
    }
    acc.summary.push(format!(
        "Detected {} effect/failure delta(s) in base-vs-head diff hunks.",
        detail.effect_deltas.len()
    ));
    for delta in detail.effect_deltas.iter().take(6) {
        let snippet = delta
            .after_snippet
            .as_deref()
            .or(delta.before_snippet.as_deref())
            .unwrap_or(&delta.target);
        acc.citations.push(ReviewCitation {
            kind: delta.category.clone(),
            label: format!(
                "{:?} {} ({})",
                delta.change_kind, delta.category, delta.target
            ),
            file: Some(delta.file.clone()),
            line: Some(delta.line),
            commit_sha: None,
            snippet: snippet.to_string(),
            provenance: delta.provenance,
        });
    }
}

fn collect_tests_and_ael(detail: &ReviewStoryDetail, acc: &mut QaAcc) {
    collect_linked_test_citations(detail, acc);
    collect_ael_citations(detail, acc);
}

fn collect_linked_test_citations(detail: &ReviewStoryDetail, acc: &mut QaAcc) {
    if detail.linked_tests.is_empty() {
        acc.gaps
            .push("No linked test files matched this story.".to_string());
        return;
    }
    acc.summary.push(format!(
        "{} linked test file(s) found (not executed by Workbench).",
        detail.linked_tests.len()
    ));
    for test in detail.linked_tests.iter().take(4) {
        acc.citations.push(ReviewCitation {
            kind: "test".to_string(),
            label: test.path.clone(),
            file: Some(test.path.clone()),
            line: None,
            commit_sha: None,
            snippet: format!("{} — {}", test.binding_evidence.join("; "), test.status_note),
            provenance: test.provenance,
        });
    }
}

fn collect_ael_citations(detail: &ReviewStoryDetail, acc: &mut QaAcc) {
    if detail.ael.matched_contracts.is_empty() {
        acc.gaps.push(detail.ael.status_note.clone());
        return;
    }
    let tag = if detail.ael.revision_status == AelRevisionStatus::LocalOnly {
        " (local-only, untracked)"
    } else {
        ""
    };
    acc.summary.push(format!(
        "{} AEL binding(s) matched{tag}.",
        detail.ael.matched_contracts.len()
    ));
    for item in detail.ael.matched_contracts.iter().take(4) {
        acc.citations.push(ReviewCitation {
            kind: "ael".to_string(),
            label: format!("{} ({})", item.title, item.kind),
            file: None,
            line: None,
            commit_sha: None,
            snippet: item.binding_evidence.join("; "),
            provenance: item.provenance,
        });
    }
}

fn collect_keyword_matches(
    story: &ReviewStory,
    detail: &ReviewStoryDetail,
    lower_query: &str,
    acc: &mut QaAcc,
) {
    let tokens: Vec<&str> = lower_query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 3)
        .collect();
    if tokens.is_empty() {
        return;
    }
    for sym in &detail.changed_symbols {
        let sym_lower = sym.name.to_ascii_lowercase();
        if !tokens.iter().any(|tok| sym_lower.contains(tok)) {
            continue;
        }
        acc.citations.push(ReviewCitation {
            kind: "symbol".to_string(),
            label: format!("{} ({})", sym.name, sym.kind),
            file: Some(sym.file.clone()),
            line: Some(sym.line),
            commit_sha: None,
            snippet: sym
                .after_signature
                .clone()
                .or_else(|| sym.before_signature.clone())
                .unwrap_or_else(|| sym.name.clone()),
            provenance: Provenance::Resolved,
        });
    }
    for diff in &detail.file_diffs {
        search_diff_hunks(diff, &tokens, &mut acc.citations);
    }
    if !acc.citations.is_empty() {
        acc.summary.push(format!(
            "Found {} local match(es) in story `{}`.",
            acc.citations.len(),
            story.title
        ));
    }
}

fn search_diff_hunks(diff: &ReviewFileDiff, tokens: &[&str], citations: &mut Vec<ReviewCitation>) {
    for hunk in &diff.hunks {
        for dl in &hunk.lines {
            if citations.len() >= 8 {
                return;
            }
            let text_lower = dl.text.to_ascii_lowercase();
            if !tokens.iter().any(|tok| text_lower.contains(tok)) {
                continue;
            }
            let line_no = dl.new_line.or(dl.old_line).unwrap_or(hunk.new_start);
            citations.push(ReviewCitation {
                kind: "hunk".to_string(),
                label: format!("{}:{line_no}", diff.path),
                file: Some(diff.path.clone()),
                line: Some(line_no),
                commit_sha: None,
                snippet: dl.text.trim().chars().take(120).collect(),
                provenance: Provenance::Resolved,
            });
        }
    }
}
