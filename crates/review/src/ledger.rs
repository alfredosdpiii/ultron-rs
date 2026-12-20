//! The autoreview fates ledger (`autoreview/lessons.ts`): what happened to each posted finding, and the rules a
//! repository's recent fates support. Pure functions; the state file and Hindsight retention live elsewhere.

use std::collections::{HashMap, HashSet};

use ai::OrderedMap;
use ultron_json::{impl_json_string_enum, impl_json_struct};

pub const MIN_SAMPLES: u32 = 5;
pub const LOWER_BELOW: f64 = 0.5;
pub const FATE_DAYS: i64 = 180;
pub const MAX_FATES_PER_REPO: usize = 400;
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FateKind {
    Accepted,
    Rejected,
}

impl_json_string_enum!(FateKind {
    Accepted => "accepted",
    Rejected => "rejected",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Fate {
    /// The posted finding's id within its pull request.
    pub id: String,
    /// `host/owner/repo#N`.
    pub pull: String,
    pub file: String,
    pub line: i64,
    pub category: String,
    /// The kind of pass that raised it: `fast`, `deep:<lens>`, `structure:<shape>`, `compiled` or `hybrid`.
    pub kind: String,
    pub level: String,
    pub claim: String,
    pub fate: FateKind,
    /// How the fate was observed.
    pub how: String,
    /// ISO time of the observation.
    pub at: String,
}

impl_json_struct!(Fate {
    required id: "id",
    required pull: "pull",
    required file: "file",
    required line: "line",
    required category: "category",
    required kind: "kind",
    required level: "level",
    required claim: "claim",
    required fate: "fate",
    required how: "how",
    required at: "at",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Lesson {
    pub category: String,
    pub kind: String,
    pub accepted: u32,
    pub rejected: u32,
    /// Fewer than half accepted on a full sample: such findings are posted at `low`.
    pub lowered: bool,
}

impl_json_struct!(Lesson {
    required category: "category",
    required kind: "kind",
    required accepted: "accepted",
    required rejected: "rejected",
    required lowered: "lowered",
});

/// What a review thread shows about a posted finding.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadState {
    pub id: String,
    pub resolved: bool,
    pub thumbs_up: u32,
    pub thumbs_down: u32,
    /// Human replies in the thread (excluding the reviewing account's own comments).
    pub replies: Vec<String>,
}

impl_json_struct!(ThreadState {
    required id: "id",
    required resolved: "resolved",
    default thumbs_up: "thumbsUp" = 0,
    default thumbs_down: "thumbsDown" = 0,
    default replies: "replies" = Vec::new(),
});

#[derive(Debug, Clone, PartialEq)]
pub struct PostedFinding {
    pub id: String,
    pub file: String,
    pub line: i64,
    pub claim: String,
    pub severity: String,
    pub category: Option<String>,
    pub kind: Option<String>,
    pub comment_id: Option<i64>,
    pub status: String,
}

impl_json_struct!(PostedFinding {
    required id: "id",
    required file: "file",
    required line: "line",
    required claim: "claim",
    required severity: "severity",
    optional category: "category",
    optional kind: "kind",
    optional comment_id: "commentId",
    required status: "status",
});

#[derive(Debug, Clone, Default)]
pub struct FateInput {
    pub pull: String,
    pub now: String,
    pub findings: Vec<PostedFinding>,
    /// The re-review's status of each earlier finding, by id (absent: the state's own status).
    pub statuses: HashMap<String, String>,
    /// Threads by the database id of their first comment.
    pub threads: HashMap<i64, ThreadState>,
    /// Threads this account resolved itself (a fixed finding), never a human's dismissal.
    pub resolved_by_us: HashSet<String>,
    /// The pull request merged: a finding still open then was passed over.
    pub merged: bool,
}

fn reaction_fate(thread: Option<&ThreadState>) -> Option<(FateKind, &'static str)> {
    let (up, down) = thread.map_or((0, 0), |thread| (thread.thumbs_up, thread.thumbs_down));
    if down > 0 && up == 0 {
        Some((FateKind::Rejected, "thumbs down on the comment"))
    } else if up > 0 && down == 0 {
        Some((FateKind::Accepted, "thumbs up on the comment"))
    } else {
        None
    }
}

const AGREE_PREFIXES: &[&str] = &[
    "agreed",
    "agree",
    "good catch",
    "great catch",
    "nice catch",
    "fair point",
    "valid point",
    "good point",
    "makes sense",
    "correct",
    "spot on",
    "you're right",
    "you are right",
    "will fix",
    "fixed",
    "done",
    "addressed",
];

const REJECT_PHRASES: &[&str] = &[
    "disagree",
    "not a bug",
    "false positive",
    "won't fix",
    "wontfix",
    "by design",
    "working as intended",
    "intended",
    "intentional",
    "cannot happen",
    "can't happen",
    "does not apply",
    "doesn't apply",
    "incorrect",
    "not quite",
    "not true",
    "trade-off",
    "tradeoff",
    "predates this pr",
    "pre-existing",
];

/// How a resolved or merged thread with an explicit human agreement is recorded.
pub const AGREED_IN_REPLY: &str = "agreed in thread reply";

fn strip_leading_mentions(text: &str) -> &str {
    let mut rest = text.trim_start();
    while rest.starts_with('@') {
        rest = match rest.find(char::is_whitespace) {
            Some(pos) => rest[pos..].trim_start(),
            None => "",
        };
    }
    rest
}

fn starts_with_phrase(text: &str, phrase: &str) -> bool {
    let Some(after) = text.strip_prefix(phrase) else {
        return false;
    };
    after.chars().next().is_none_or(|ch| !ch.is_alphanumeric())
}

fn reply_agrees(body: &str) -> bool {
    let normalized = strip_leading_mentions(body).to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    if REJECT_PHRASES.iter().any(|phrase| normalized.contains(phrase)) {
        return false;
    }
    AGREE_PREFIXES
        .iter()
        .any(|phrase| starts_with_phrase(&normalized, phrase))
}

fn thread_agreed_in_reply(thread: Option<&ThreadState>) -> bool {
    let Some(thread) = thread else {
        return false;
    };
    let has_rejection = thread.replies.iter().any(|body| {
        let lower = body.to_ascii_lowercase();
        REJECT_PHRASES.iter().any(|phrase| lower.contains(phrase))
    });
    !has_rejection && thread.replies.iter().any(|body| reply_agrees(body))
}

fn is_merged_open(finding: &PostedFinding, status: &str, merged: bool) -> bool {
    merged && finding.comment_id.is_some() && finding.severity != "nit" && matches!(status, "open" | "still_present")
}

fn decide_finding_fate(finding: &PostedFinding, input: &FateInput) -> Option<(FateKind, &'static str)> {
    let status = input.statuses.get(&finding.id).unwrap_or(&finding.status).as_str();
    let thread = finding.comment_id.and_then(|id| input.threads.get(&id));
    if let Some(reaction) = reaction_fate(thread) {
        return Some(reaction);
    }
    if status == "fixed" {
        return Some((FateKind::Accepted, "fixed in a later commit"));
    }
    let resolved_by_human = thread.is_some_and(|t| t.resolved && !input.resolved_by_us.contains(&t.id));
    if resolved_by_human && status != "not_applicable" {
        if thread_agreed_in_reply(thread) {
            return Some((FateKind::Accepted, AGREED_IN_REPLY));
        }
        if finding.severity != "nit" {
            return Some((FateKind::Rejected, "the thread was resolved without a fix"));
        }
        return None;
    }
    if is_merged_open(finding, status, input.merged) {
        if thread_agreed_in_reply(thread) {
            return Some((FateKind::Accepted, AGREED_IN_REPLY));
        }
        return Some((FateKind::Rejected, MERGED_OPEN));
    }
    None
}

/// The fates the current observation settles. A finding with nothing new about it yields none. A finding never posted
/// as a review comment (listed only in the review body: over the comment budget, or off the diff) is not rejected by
/// a merge: nobody could react to it (fisher-ki-saas#2945: 199 of 200 findings "merged with the finding open").
pub fn fates_of(input: &FateInput) -> Vec<Fate> {
    input
        .findings
        .iter()
        .filter_map(|finding| {
            let (fate, how) = decide_finding_fate(finding, input)?;
            Some(Fate {
                id: finding.id.clone(),
                pull: input.pull.clone(),
                file: finding.file.clone(),
                line: finding.line,
                category: finding.category.clone().unwrap_or_else(|| "unknown".to_string()),
                kind: finding.kind.clone().unwrap_or_else(|| "unknown".to_string()),
                level: finding.severity.clone(),
                claim: finding.claim.clone(),
                fate,
                how: how.to_string(),
                at: input.now.clone(),
            })
        })
        .collect()
}

/// How a merge with a posted finding still open is recorded.
pub const MERGED_OPEN: &str = "merged with the finding open";

/// The ledger without the merge rejections of findings that were never posted as review comments (`unposted`:
/// `(pull, id)`): fates recorded before [`fates_of`] stopped making them. Rust only; the TypeScript ledger has none.
pub fn without_unposted_merges(ledger: &[Fate], unposted: &HashSet<(String, String)>) -> Vec<Fate> {
    ledger
        .iter()
        .filter(|fate| fate.how != MERGED_OPEN || !unposted.contains(&(fate.pull.clone(), fate.id.clone())))
        .cloned()
        .collect()
}

/// The ledger with these fates added; a finding's later fate replaces its earlier one, bounded per repository.
pub fn merge_fates(ledger: &[Fate], fates: &[Fate]) -> Vec<Fate> {
    let mut by_key: OrderedMap<String, Fate> = OrderedMap::new();
    for fate in ledger.iter().chain(fates) {
        by_key.insert(format!("{}:{}", fate.pull, fate.id), fate.clone());
    }
    let mut merged: Vec<Fate> = by_key.into_values().collect();
    merged.sort_by(|a, b| jsrt::collate::locale_compare(&a.at, &b.at));
    let excess = merged.len().saturating_sub(MAX_FATES_PER_REPO);
    merged.split_off(excess)
}

/// The rules a repository's recent fates support.
pub fn lessons_for(ledger: &[Fate], now: &str) -> Vec<Lesson> {
    let since = jsrt::date::parse_date(now).map(|now| now - FATE_DAYS * DAY_MS);
    let mut groups: OrderedMap<(String, String), (u32, u32)> = OrderedMap::new();
    for fate in ledger {
        let Some(at) = jsrt::date::parse_date(&fate.at) else {
            continue;
        };
        if since.is_none_or(|since| at < since) {
            continue;
        }
        let key = (fate.category.clone(), fate.kind.clone());
        let counts = if let Some(existing) = groups.get_mut(&key) {
            existing
        } else {
            groups.insert(key.clone(), (0, 0));
            groups.get_mut(&key).expect("just inserted")
        };
        match fate.fate {
            FateKind::Accepted => counts.0 += 1,
            FateKind::Rejected => counts.1 += 1,
        }
    }
    let mut lessons: Vec<Lesson> = groups
        .into_iter()
        .filter(|(_, (accepted, rejected))| accepted + rejected >= MIN_SAMPLES)
        .map(|((category, kind), (accepted, rejected))| Lesson {
            category,
            kind,
            accepted,
            rejected,
            lowered: f64::from(accepted) / f64::from(accepted + rejected) < LOWER_BELOW,
        })
        .collect();
    lessons.sort_by(|a, b| {
        jsrt::collate::locale_compare(&a.category, &b.category)
            .then_with(|| jsrt::collate::locale_compare(&a.kind, &b.kind))
    });
    lessons
}
