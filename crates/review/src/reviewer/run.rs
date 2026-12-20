//! Execution of a prepared pull-request review: checkout, diff/promotion preparation, test environment setup,
//! engine invocation, GitHub posting (or dry-run output), state persistence, and thread resolution.

use std::collections::HashMap;

use ai::OrderedMap;
use ultron_json::JsonValue as Value;

use super::diffs::{PreparedDiffs, changed_lines, prepare_diffs};
use super::publish::{finalize_posted_threads, persist_review_state, publish_review, write_posted_review_record};
use super::spec::{build_engine_spec, prepare_test_env};
use super::{Outcome, Prepared, Reviewed, ReviewerDeps, github_of, pull_state_key, seconds, short};
use crate::ban::banned_reason;
use crate::checkout::{Checkout, PullHeads, make_private_dir, random_hex};
use crate::github::{Comment, Error, GitHub, PullRef, PullRequest, ReviewCommentInput, ReviewInput, pull_key};
use crate::ledger::ThreadState;
use crate::local::without_guide_mentions;
use crate::plan::{EngineResult, PlanOptions, PromotionNote, ReviewPlan, plan_review};
use crate::state::{PostedFinding, PullState, to_json_1};

/// A reply in a finding's thread is cut to this many characters for the re-check.
pub const MAX_REPLY_CHARS: usize = 2000;

/// Review records kept: the newest this many.
pub const MAX_REVIEW_RECORDS: usize = 200;

pub(super) fn thread_states(
    threads: OrderedMap<i64, crate::github::ReviewThread>,
    review_comments: &[Comment],
    me: &str,
) -> HashMap<i64, ThreadState> {
    let mut replies_by_root: HashMap<i64, Vec<String>> = HashMap::new();
    for comment in review_comments {
        let Some(root) = comment.in_reply_to else {
            continue;
        };
        if comment.user.eq_ignore_ascii_case(me) {
            continue;
        }
        replies_by_root.entry(root).or_default().push(comment.body.clone());
    }
    threads
        .into_iter()
        .map(|(id, thread)| {
            let replies = replies_by_root.remove(&id).unwrap_or_default();
            (
                id,
                ThreadState {
                    id: thread.id,
                    resolved: thread.resolved,
                    thumbs_up: thread.thumbs_up,
                    thumbs_down: thread.thumbs_down,
                    replies,
                },
            )
        })
        .collect()
}

/// An earlier finding's status as the re-review settled it.
pub(super) struct EarlierStatus {
    pub(super) id: String,
    pub(super) status: String,
    pub(super) line: i64,
}

fn earlier_statuses(result: &Value) -> Vec<EarlierStatus> {
    let mut out = Vec::new();
    if let Some(Value::Array(items)) = result.get("earlier") {
        for item in items {
            out.push(EarlierStatus {
                id: crate::github::text(item.get("id")),
                status: crate::github::text(item.get("status")),
                line: item.get("line").and_then(Value::as_i64).unwrap_or(0),
            });
        }
    }
    out
}

/// Dismiss this account's requests for changes on the pull request, after a review at `head` that blocks nothing.
/// Never fails a review: an error (an account that may not dismiss reviews there) is logged.
pub(super) fn lift_own_blocks(deps: &ReviewerDeps, github: &GitHub, r: &PullRef, me: &str, head: &str, name: &str) {
    let reviews = match github.reviews(r) {
        Ok(reviews) => reviews,
        Err(error) => {
            (deps.log)(&format!(
                "{name}: the earlier requests for changes were not read: {error}"
            ));
            return;
        }
    };
    let message = format!(
        "Lifted by the review of `{}`: none of its findings blocks the merge.",
        short(head)
    );
    for review in reviews
        .iter()
        .filter(|review| review.user.to_lowercase() == me && review.state == "CHANGES_REQUESTED")
    {
        match github.dismiss_review(r, review.id, &message) {
            Ok(()) => (deps.log)(&format!(
                "{name}: dismissed its request for changes at {}",
                short(&review.commit_id)
            )),
            Err(error) => (deps.log)(&format!(
                "{name}: its request for changes at {} was not dismissed: {error}",
                short(&review.commit_id)
            )),
        }
    }
}

/// Writes `<dir>/reviews/<name>.json` and removes the oldest records beyond [`MAX_REVIEW_RECORDS`].
pub(super) fn write_review_record(dir: &str, name: &str, record: &Value) -> std::io::Result<()> {
    let reviews = jsrt::path::join(&[dir, "reviews"]);
    make_private_dir(&reviews)?;
    write_private(
        &jsrt::path::join(&[&reviews, &format!("{name}.json")]),
        &format!("{}\n", to_json_1(record)),
    )?;
    let mut records: Vec<(std::time::SystemTime, std::path::PathBuf)> = std::fs::read_dir(&reviews)?
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if records.len() > MAX_REVIEW_RECORDS {
        records.sort();
        for (_, path) in &records[..records.len() - MAX_REVIEW_RECORDS] {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(())
}

pub(super) fn write_private(path: &str, text: &str) -> std::io::Result<()> {
    config::paths::write_private(std::path::Path::new(path), text)
}

pub(super) fn review_input(head: &str, plan: &ReviewPlan) -> ReviewInput {
    ReviewInput {
        commit_id: head.into(),
        event: plan.event.into(),
        body: plan.body.clone(),
        comments: plan
            .comments
            .iter()
            .map(|comment| ReviewCommentInput {
                path: comment.path.clone(),
                line: comment.line,
                side: comment.side.into(),
                start_line: comment.start_line,
                start_side: comment.start_line.and(comment.start_side.map(String::from)),
                body: comment.body.clone(),
            })
            .collect(),
    }
}

/// The number after the highest `<short_sha>-<n>` id among `findings` (1 when there is none).
pub(super) fn next_finding_number(findings: &[PostedFinding], short_sha: &str) -> usize {
    findings
        .iter()
        .filter_map(|finding| {
            finding
                .id
                .strip_prefix(short_sha)?
                .strip_prefix('-')?
                .parse::<usize>()
                .ok()
        })
        .max()
        .map_or(1, |highest| highest + 1)
}

/// Review a prepared pull request and post the review (or write it to the dry-run directory).
pub fn run_review(deps: &ReviewerDeps, prepared: &Prepared) -> Result<Outcome, Error> {
    let candidate = &prepared.candidate;
    let (account, r) = (&candidate.account, &candidate.pull);
    let key = pull_state_key(account, r);
    let name = format!("{} as {}", pull_key(r), account.login);
    let head = prepared.pull.head_sha.clone();
    if let Some(reason) = banned_now(deps, prepared) {
        return Ok(Outcome::Skipped(reason));
    }
    let saved: PullState = deps.store.read().pulls.get(&key).cloned().unwrap_or_default();
    (deps.log)(&format!("{name}: reviewing {} ({})", short(&head), prepared.reason));
    let failed = FailedAttempt {
        deps,
        key: &key,
        head: &head,
    };
    let scratch = jsrt::path::join(&[
        &jsrt::fs::temp_dir().to_string_lossy(),
        &format!("ultron-autoreview-diff-{}", random_hex(6)),
    ]);
    make_private_dir(&scratch).map_err(|e| Error::Other(format!("{scratch}: {e}")))?;
    let mut checkout: Option<Checkout> = None;
    let outcome = review_in(deps, prepared, &saved, &scratch, &mut checkout);
    match &outcome {
        Err(Error::RateLimit { .. }) | Ok(_) => {}
        Err(_) => failed.record(),
    }
    let _ = std::fs::remove_dir_all(&scratch);
    if let Some(checkout) = &checkout {
        checkout.cleanup();
    }
    outcome
}

/// Counts a failed attempt at a head commit: by [`FailedAttempt::record`], or when the review panics.
struct FailedAttempt<'a> {
    deps: &'a ReviewerDeps,
    key: &'a str,
    head: &'a str,
}

impl FailedAttempt<'_> {
    fn record(&self) {
        if let Err(error) = self
            .deps
            .store
            .update_pull(self.key, |state, _| state.attempt_failed(self.head))
        {
            (self.deps.log)(&format!("{}: the failed attempt was not recorded: {error}", self.key));
        }
    }
}

impl Drop for FailedAttempt<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.record();
        }
    }
}

/// The skip reason when the prepared pull request's author is banned for its account now (the list re-read).
fn banned_now(deps: &ReviewerDeps, prepared: &Prepared) -> Option<String> {
    let author = &prepared.pull.author;
    deps.bans
        .refresh()
        .banned(&prepared.candidate.account, author)
        .map(|_| banned_reason(author))
}

#[expect(clippy::too_many_arguments, reason = "internal review plan builder")]
fn build_review_plan(
    deps: &ReviewerDeps,
    result: &EngineResult,
    raw: &Value,
    pull: &PullRequest,
    state: &str,
    diffs: &mut PreparedDiffs,
    me: &str,
    name: &str,
) -> ReviewPlan {
    let mut plan = plan_review(
        result,
        &PlanOptions {
            self_authored: pull.author.to_lowercase() == me,
            state: state.into(),
            head_sha: pull.head_sha.clone(),
            since_sha: diffs.since_sha.take(),
            signature: deps.config.signature,
            block_at: Some(deps.config.block_at.clone()),
            never_request_changes: deps.config.never_request_changes,
            max_comments: Some(deps.config.max_comments.0 as i64),
            max_pr_lines: Some(deps.config.max_pr_lines.0 as i64),
            promotion: diffs.promotion.as_ref().map(|delta| PromotionNote {
                sources: delta.sources.clone(),
                carried_lines: delta.carried_lines,
                carried_files: delta.carried_files,
                context_files: delta.context_files,
                missing: delta.missing.clone(),
                entire: changed_lines(&delta.diff) == 0,
            }),
            fresh_lines: diffs.fresh_lines.take(),
        },
    );
    let guide_names: Vec<String> = match raw.get("guideNames") {
        Some(Value::Array(names)) => names.iter().filter_map(|n| n.as_str().map(String::from)).collect(),
        _ => Vec::new(),
    };
    let (checked, withheld) = without_guide_mentions(&plan, &guide_names);
    if !withheld.is_empty() {
        plan = checked;
        (deps.log)(&format!(
            "{name}: withheld {}: it named a private review guide",
            withheld.join("; ")
        ));
    }
    plan
}

fn pull_lifecycle_state(current: &PullRequest) -> &'static str {
    if current.state == "open" {
        "open"
    } else if current.merged {
        "merged"
    } else {
        "closed"
    }
}

fn prepare_checkout_slot(
    deps: &ReviewerDeps,
    prepared: &Prepared,
    checkout_slot: &mut Option<Checkout>,
    name: &str,
) -> Option<Outcome> {
    let (account, r) = (&prepared.candidate.account, &prepared.candidate.pull);
    let heads = PullHeads {
        head_sha: prepared.pull.head_sha.clone(),
        base_ref: prepared.pull.base_ref.clone(),
        base_sha: prepared.pull.base_sha.clone(),
    };
    match deps
        .tokens
        .env(account)
        .and_then(|env| deps.checkouts.prepare(r, &heads, &env))
    {
        Ok(prepared_checkout) => {
            *checkout_slot = Some(prepared_checkout);
            None
        }
        Err(Error::StaleHead(message)) => Some(Outcome::Requeue(message)),
        Err(error) => {
            (deps.log)(&format!("{name}: no checkout, reviewing the diff only: {error}"));
            None
        }
    }
}

fn check_after_review(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    name: &str,
) -> Result<Result<PullRequest, Outcome>, Error> {
    let current = github.pull(&prepared.candidate.pull)?;
    let state = pull_lifecycle_state(&current);
    if pull_lifecycle_state(&prepared.pull) == "open" && state != "open" {
        (deps.log)(&format!(
            "{name}: the pull request was {state} during the review; discarded"
        ));
        return Ok(Err(Outcome::Skipped(format!(
            "the pull request was {state} during the review"
        ))));
    }
    if current.head_sha != prepared.pull.head_sha {
        (deps.log)(&format!(
            "{name}: the head moved to {} during the review; discarded",
            short(&current.head_sha)
        ));
        return Ok(Err(Outcome::Requeue("the head commit moved during the review".into())));
    }
    if let Some(reason) = banned_now(deps, prepared) {
        (deps.log)(&format!("{name}: {reason}; the finished review was discarded"));
        return Ok(Err(Outcome::Skipped(reason)));
    }
    Ok(Ok(current))
}

#[expect(clippy::too_many_arguments, reason = "internal review completion logger")]
fn log_review_done(
    deps: &ReviewerDeps,
    prepared: &Prepared,
    name: &str,
    short_sha: &str,
    plan: &ReviewPlan,
    finding_count: usize,
    resolved_count: usize,
    ack_to_post_ms: Option<i64>,
) {
    let elapsed_s = jsrt::number::to_string(jsrt::number::round(
        ((deps.now)() - prepared.candidate.picked_at) as f64 / 1000.0,
    ));
    let ack_tail = ack_to_post_ms.map_or(String::new(), |ms| {
        format!(", {} after the acknowledgement", seconds(ms))
    });
    (deps.log)(&format!(
        "{name}: {} {} for {short_sha}: {finding_count} findings, {} inline, {resolved_count} threads resolved, {elapsed_s} s from pickup{ack_tail}",
        if prepared.dry_run { "dry-run" } else { "posted" },
        plan.event,
        plan.comments.len(),
    ));
}

struct ReviewContext {
    diffs: PreparedDiffs,
    earlier: Vec<PostedFinding>,
    review_comments: Vec<Comment>,
    spec: Value,
}

#[expect(clippy::too_many_arguments, reason = "internal review context builder")]
fn gather_review_context(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    saved: &PullState,
    checkout: Option<&Checkout>,
    scratch: &str,
    me: &str,
    name: &str,
) -> Result<ReviewContext, Error> {
    let r = &prepared.candidate.pull;
    let review_comments = github.review_comments(r)?;
    let ci = github.check_summary(r, &prepared.pull.head_sha)?;
    let earlier: Vec<PostedFinding> = saved.findings.iter().filter(|f| f.status == "open").cloned().collect();
    let diffs = prepare_diffs(deps, github, prepared, checkout, scratch, name)?;
    let env_setup = prepare_test_env(deps, github, prepared, checkout)?;
    let spec = build_engine_spec(
        deps,
        github,
        prepared,
        checkout,
        &diffs,
        &env_setup,
        &review_comments,
        &earlier,
        ci.as_deref(),
        scratch,
        me,
        name,
    );
    Ok(ReviewContext {
        diffs,
        earlier,
        review_comments,
        spec,
    })
}

#[expect(clippy::too_many_arguments, reason = "internal review publisher and recorder")]
fn publish_and_record(
    deps: &ReviewerDeps,
    github: &GitHub,
    prepared: &Prepared,
    saved: &PullState,
    key: &str,
    current: &PullRequest,
    raw: Value,
    result: &EngineResult,
    reviewed_at_ms: i64,
    mut ctx: ReviewContext,
    me: &str,
    name: &str,
) -> Result<Outcome, Error> {
    let head = prepared.pull.head_sha.clone();
    let state = pull_lifecycle_state(current);
    let mut plan = build_review_plan(deps, result, &raw, &prepared.pull, state, &mut ctx.diffs, me, name);
    let reviewed_at = jsrt::date::iso_string((deps.now)());
    let short_sha = short(&head);
    let statuses = earlier_statuses(&raw);
    let published = publish_review(
        deps,
        github,
        prepared,
        saved,
        result,
        &raw,
        &mut plan,
        &ctx.earlier,
        &statuses,
        &ctx.review_comments,
        me,
        name,
    )?;
    if !prepared.dry_run {
        write_posted_review_record(
            deps,
            prepared,
            &plan,
            &published,
            &raw,
            ctx.diffs.promotion.as_ref(),
            name,
        );
    }
    let ack_to_post_ms = prepared.ack_at.map(|at| ((deps.now)() - at).max(0));
    persist_review_state(
        deps,
        prepared,
        key,
        result,
        &raw,
        &plan,
        &published,
        &statuses,
        &reviewed_at,
        reviewed_at_ms,
        ack_to_post_ms,
    )?;
    let resolved = finalize_posted_threads(deps, github, prepared, saved, &plan, &statuses, state, me, name);
    log_review_done(
        deps,
        prepared,
        name,
        &short_sha,
        &plan,
        result.findings.len(),
        resolved.len(),
        ack_to_post_ms,
    );
    let reviewed = Box::new(Reviewed {
        verdict: plan.verdict.name(),
        sha: head,
        result: raw,
        plan,
        review_id: published.review_id,
        path: published.path,
    });
    Ok(if prepared.dry_run {
        Outcome::DryRun(reviewed)
    } else {
        Outcome::Posted(reviewed)
    })
}

fn review_in(
    deps: &ReviewerDeps,
    prepared: &Prepared,
    saved: &PullState,
    scratch: &str,
    checkout_slot: &mut Option<Checkout>,
) -> Result<Outcome, Error> {
    let (account, r) = (&prepared.candidate.account, &prepared.candidate.pull);
    let github = github_of(deps, account);
    let key = pull_state_key(account, r);
    let name = format!("{} as {}", pull_key(r), account.login);
    let me = account.login.to_lowercase();

    if let Some(early) = prepare_checkout_slot(deps, prepared, checkout_slot, &name) {
        return Ok(early);
    }
    let ctx = gather_review_context(
        deps,
        &github,
        prepared,
        saved,
        checkout_slot.as_ref(),
        scratch,
        &me,
        &name,
    )?;
    if let Some(reason) = banned_now(deps, prepared) {
        (deps.log)(&format!("{name}: {reason}; the review was not started"));
        return Ok(Outcome::Skipped(reason));
    }
    let raw = deps.engine.review(&ctx.spec, None).map_err(Error::Other)?;
    let result = EngineResult::parse(&raw).map_err(Error::Other)?;
    let reviewed_at_ms = (deps.now)();
    let current = match check_after_review(deps, &github, prepared, &name)? {
        Ok(current) => current,
        Err(early) => return Ok(early),
    };
    publish_and_record(
        deps,
        &github,
        prepared,
        saved,
        &key,
        &current,
        raw,
        &result,
        reviewed_at_ms,
        ctx,
        &me,
        &name,
    )
}
