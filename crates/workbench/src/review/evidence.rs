use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::model::{OverlayEntry, Provenance};
use crate::review::analysis::should_skip_entry;
use crate::review::git::{blob_sha_at_rev, short_sha};
use crate::review::stories::is_test_path;
use crate::review::types::{
    AelRevisionStatus,
    CaptureRevisionStatus,
    EvidenceGap,
    LinkedTest,
    ReviewAelContext,
    ReviewCaptureEvidence,
    ReviewFileSummary,
    ReviewSymbolChange,
    TestExecutionStatus,
};
use crate::store::WorkbenchStore;
use crate::walk::walk_dir;

const MAX_TEST_FILES_SCANNED: usize = 600;
const MAX_LINKED_TESTS: usize = 30;

struct TestMatchTarget<'a> {
    changed_set: BTreeSet<&'a str>,
    stems: Vec<String>,
    sym_names: Vec<&'a str>,
}

/// Discovers test files bound to the story via diff membership or explicit import/symbol references.
pub fn find_linked_tests(
    repo_root: &Path,
    story_files: &[ReviewFileSummary],
    changed_symbols: &[ReviewSymbolChange],
) -> Vec<LinkedTest> {
    let mut linked: BTreeMap<String, LinkedTest> = BTreeMap::new();
    for file in story_files.iter().filter(|f| f.is_test) {
        linked.insert(
            file.path.clone(),
            LinkedTest {
                path: file.path.clone(),
                changed_in_diff: true,
                binding_evidence: vec!["Modified in this story's diff".to_string()],
                provenance: Provenance::Resolved,
                execution_status: TestExecutionStatus::NotRun,
                status_note: "Test file exists in diff; not executed by Workbench for this revision"
                    .to_string(),
            },
        );
    }
    let target = TestMatchTarget {
        changed_set: story_files.iter().map(|f| f.path.as_str()).collect(),
        stems: story_files
            .iter()
            .filter(|f| !f.is_test)
            .filter_map(|f| Path::new(&f.path).file_stem().and_then(|s| s.to_str()))
            .filter(|s| s.len() >= 4)
            .map(str::to_ascii_lowercase)
            .collect(),
        sym_names: changed_symbols
            .iter()
            .filter(|s| s.name.len() >= 4)
            .map(|s| s.name.as_str())
            .collect(),
    };
    scan_repo_tests(repo_root, &target, &mut linked);
    linked.into_values().take(MAX_LINKED_TESTS).collect()
}

fn scan_repo_tests(
    repo_root: &Path,
    target: &TestMatchTarget<'_>,
    linked: &mut BTreeMap<String, LinkedTest>,
) {
    let mut scanned = 0usize;
    let entries = walk_dir(repo_root, |path, _is_dir| {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        !should_skip_entry(name)
    });
    for entry in entries {
        if !entry.is_file() || scanned >= MAX_TEST_FILES_SCANNED || linked.len() >= MAX_LINKED_TESTS
        {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(repo_root) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if !is_test_path(&rel_str) {
            continue;
        }
        scanned += 1;
        if let Ok(content) = std::fs::read_to_string(entry.path()) {
            record_test_match(&rel_str, &content, target, linked);
        }
    }
}

fn record_test_match(
    rel_str: &str,
    content: &str,
    target: &TestMatchTarget<'_>,
    linked: &mut BTreeMap<String, LinkedTest>,
) {
    let evidence = collect_test_binding_evidence(content, &target.stems, &target.sym_names);
    if evidence.is_empty() {
        return;
    }
    if let Some(existing) = linked.get_mut(rel_str) {
        for item in evidence {
            if !existing.binding_evidence.contains(&item) {
                existing.binding_evidence.push(item);
            }
        }
        return;
    }
    let has_symbol = evidence.iter().any(|e| e.starts_with("References symbol "));
    linked.insert(
        rel_str.to_string(),
        LinkedTest {
            path: rel_str.to_string(),
            changed_in_diff: target.changed_set.contains(rel_str),
            binding_evidence: evidence,
            provenance: if has_symbol {
                Provenance::Resolved
            } else {
                Provenance::Heuristic
            },
            execution_status: TestExecutionStatus::NotRun,
            status_note: "Test file exists in repo; not executed by Workbench for this revision"
                .to_string(),
        },
    );
}

fn collect_test_binding_evidence(
    content: &str,
    stems: &[String],
    sym_names: &[&str],
) -> Vec<String> {
    let mut evidence = Vec::new();
    let lower = content.to_ascii_lowercase();
    for stem in stems {
        if lower.contains(stem) {
            evidence.push(format!("Imports/mentions module `{stem}`"));
            if evidence.len() >= 3 {
                break;
            }
        }
    }
    for sym in sym_names {
        if content.contains(sym) {
            evidence.push(format!("References symbol `{sym}`"));
            if evidence.len() >= 5 {
                break;
            }
        }
    }
    evidence
}

/// Checks persisted captures in `workbench.db` against actual head blob SHAs for honesty.
pub fn resolve_story_captures(
    repo_root: &Path,
    repo_name: &str,
    head_sha: &str,
    story_files: &[ReviewFileSummary],
    store: &WorkbenchStore,
) -> Vec<ReviewCaptureEvidence> {
    let touched_comps: BTreeSet<&str> = story_files
        .iter()
        .map(|f| f.component_id.as_str())
        .collect();
    let head_blobs: BTreeMap<String, String> = story_files
        .iter()
        .filter_map(|f| {
            blob_sha_at_rev(repo_root, head_sha, &f.path).map(|sha| (f.path.clone(), sha))
        })
        .collect();
    let Ok(overlays) = store.load_overlays(repo_name, &std::collections::HashMap::new()) else {
        return Vec::new();
    };
    overlays
        .into_iter()
        .filter(|ov| {
            ov.symbol_id
                .as_deref()
                .is_some_and(|p| head_blobs.contains_key(p))
                || touched_comps.contains(ov.component_id.as_str())
        })
        .map(|ov| evaluate_capture_evidence(ov, head_sha, &head_blobs))
        .collect()
}

pub(crate) fn evaluate_capture_evidence(
    ov: OverlayEntry,
    head_sha: &str,
    head_blobs: &BTreeMap<String, String>,
) -> ReviewCaptureEvidence {
    let (revision_status, status_note) =
        match ov.symbol_id.as_deref().and_then(|p| head_blobs.get(p)) {
            Some(live_sha) if !ov.blob_sha.is_empty() && ov.blob_sha == *live_sha => (
                CaptureRevisionStatus::VerifiedForRevision,
                format!(
                    "Capture blob {} matches reviewed head revision.",
                    short_sha(live_sha)
                ),
            ),
            Some(_) => (
                CaptureRevisionStatus::StaleBlob,
                format!(
                    "Captured for older blob {}; does not match reviewed head {}.",
                    short_sha(&ov.blob_sha),
                    short_sha(head_sha)
                ),
            ),
            None => (
                CaptureRevisionStatus::Unverified,
                "Component-level capture not pinned to a specific reviewed file blob.".to_string(),
            ),
        };
    ReviewCaptureEvidence {
        id: ov.id,
        title: ov.title,
        kind: ov.kind,
        route_or_command: ov.route_or_command,
        asset_path: ov.asset_path,
        capture_mode: ov.capture_mode,
        revision_status,
        status_note,
        provenance: ov.provenance,
    }
}

/// Builds explicit, honest evidence gaps for the selected story.
pub fn build_evidence_gaps(
    head_sha: &str,
    story_files: &[ReviewFileSummary],
    omitted_count: usize,
    linked_tests: &[LinkedTest],
    ael: &ReviewAelContext,
    captures: &[ReviewCaptureEvidence],
) -> Vec<EvidenceGap> {
    let mut gaps = Vec::new();
    push_test_gap(head_sha, linked_tests, &mut gaps);
    push_ael_gap(ael, &mut gaps);
    push_capture_and_lazy_gaps(story_files, omitted_count, captures, &mut gaps);
    gaps
}

fn push_test_gap(head_sha: &str, linked_tests: &[LinkedTest], gaps: &mut Vec<EvidenceGap>) {
    if linked_tests.is_empty() {
        gaps.push(EvidenceGap {
            kind: "tests".to_string(),
            summary: "No linked test files bound to this story".to_string(),
            detail:
                "No test files in the diff or repository matched this story's changed files or symbols."
                    .to_string(),
        });
    } else {
        gaps.push(EvidenceGap {
            kind: "test_execution".to_string(),
            summary: format!(
                "{} linked test file(s) not executed for {}",
                linked_tests.len(),
                short_sha(head_sha)
            ),
            detail:
                "Test file existence proves binding only, not that tests pass for this revision."
                    .to_string(),
        });
    }
}

fn push_ael_gap(ael: &ReviewAelContext, gaps: &mut Vec<EvidenceGap>) {
    let (kind, summary) = match ael.revision_status {
        AelRevisionStatus::LocalOnly => (
            "ael_local_only",
            "AEL contracts are local-only (not committed in reviewed revision)",
        ),
        AelRevisionStatus::WorkingCopyModified => (
            "ael_working_copy",
            "AEL contracts come from a working copy that differs from the reviewed head",
        ),
        AelRevisionStatus::Unavailable => ("ael_unavailable", "AEL contracts could not be read"),
        AelRevisionStatus::Absent => ("ael_absent", "No AEL specification found"),
        AelRevisionStatus::InHead | AelRevisionStatus::InBaseAndHead => return,
    };
    gaps.push(EvidenceGap {
        kind: kind.to_string(),
        summary: summary.to_string(),
        detail: ael.status_note.clone(),
    });
}

fn push_capture_and_lazy_gaps(
    story_files: &[ReviewFileSummary],
    omitted_count: usize,
    captures: &[ReviewCaptureEvidence],
    gaps: &mut Vec<EvidenceGap>,
) {
    let has_ui = story_files
        .iter()
        .any(|f| f.path.ends_with(".tsx") || f.path.ends_with(".jsx") || f.path.ends_with(".css"));
    let has_verified = captures
        .iter()
        .any(|c| c.revision_status == CaptureRevisionStatus::VerifiedForRevision);
    if has_ui && !has_verified {
        gaps.push(EvidenceGap {
            kind: "captures".to_string(),
            summary: "No revision-verified UI capture for changed UI files".to_string(),
            detail: concat!(
                "Visual/behavior overlays are only shown as verified ",
                "when their blob SHA matches the reviewed revision."
            )
            .to_string(),
        });
    }
    if omitted_count > 0 {
        gaps.push(EvidenceGap {
            kind: "lazy_diff".to_string(),
            summary: format!("{omitted_count} additional file(s) loaded lazily on click"),
            detail: concat!(
                "Large stories bound upfront diff extraction to keep UI responsive; ",
                "select any file to load its hunks."
            )
            .to_string(),
        });
    }
}
