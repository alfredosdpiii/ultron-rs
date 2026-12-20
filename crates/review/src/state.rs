//! What autoreview remembers (`autoreview/state.ts`), in `<agentDir>/autoreview/state.json`: per account, the
//! notification cursor; per account and pull request, the last reviewed and acknowledged commits, attempts per
//! commit and the findings it posted (for re-reviews); and the recent reviews with their timings. No token is ever
//! stored.
//!
//! Writes are atomic (a temporary file renamed over the state) and serialized: within a process by a lock per state
//! file (threads wait on it), across processes by the lock directory `proper-lockfile` uses (`<state>.lock`, stale
//! after 10 s), so a one-off `ultron autoreview review`, the daemon and the TypeScript implementation share the
//! state. The daemon holds `daemon.lock` (refreshed every 5 s, stale after 15 s), so one runs per agent directory.
//!
//! Known differences, outside recorded behaviour: fields of the state are typed, so a pull request entry, a recent
//! record or a fate whose fields have the wrong JSON type is dropped on read (the TypeScript kept it as it was);
//! unknown fields are kept. Object keys are written in the state's own order (JavaScript writes integer-like keys
//! first).

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ai::OrderedMap;
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object, optional_field, optional_field_or,
    require_field,
};

use crate::checkout::make_private_dir;
use crate::github::Error;
use crate::ledger::Fate;
use jsrt::json::Num;

pub const RECENT_LIMIT: usize = 50;
pub const MAX_ATTEMPT_SHAS: usize = 8;
pub const STATE_STALE_MS: u64 = 10_000;
pub const DAEMON_STALE_MS: u64 = 15_000;
pub const DAEMON_UPDATE_MS: u64 = 5_000;

fn collect_extra(object: &JsonMap, known: &[&str]) -> OrderedMap<String, JsonValue> {
    let mut extra = OrderedMap::new();
    for (key, value) in object {
        if !known.contains(&key.as_str()) {
            extra.insert(key.clone(), value.clone());
        }
    }
    extra
}

fn append_extra(map: &mut JsonMap, extra: &OrderedMap<String, JsonValue>) {
    for (key, value) in extra {
        if !map.contains_key(key) {
            map.insert(key.clone(), value.clone());
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PostedFinding {
    /// Stable within the pull request: `<short sha>-<n>`.
    pub id: String,
    pub file: String,
    pub line: i64,
    /// The finding's level (older state files hold the old four-name severity).
    pub severity: String,
    pub claim: String,
    pub claim_hash: String,
    /// The finding's category and the kind of pass that raised it.
    pub category: Option<String>,
    pub kind: Option<String>,
    /// The commit the finding was posted on.
    pub sha: String,
    /// The inline comment, when the finding was posted inline.
    pub comment_id: Option<i64>,
    /// The review thread of that comment (the only thread this finding may resolve).
    pub thread_id: Option<String>,
    /// `open`, `fixed` or `not_applicable`.
    pub status: String,
    pub extra: OrderedMap<String, JsonValue>,
}

impl JsonEncode for PostedFinding {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("id".into(), self.id.to_json());
        map.insert("file".into(), self.file.to_json());
        map.insert("line".into(), self.line.to_json());
        map.insert("severity".into(), self.severity.to_json());
        map.insert("claim".into(), self.claim.to_json());
        map.insert("claimHash".into(), self.claim_hash.to_json());
        if let Some(ref value) = self.category {
            map.insert("category".into(), value.to_json());
        }
        if let Some(ref value) = self.kind {
            map.insert("kind".into(), value.to_json());
        }
        map.insert("sha".into(), self.sha.to_json());
        if let Some(value) = self.comment_id {
            map.insert("commentId".into(), value.to_json());
        }
        if let Some(ref value) = self.thread_id {
            map.insert("threadId".into(), value.to_json());
        }
        map.insert("status".into(), self.status.to_json());
        append_extra(&mut map, &self.extra);
        JsonValue::Object(map)
    }
}

impl JsonDecode for PostedFinding {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            id: require_field(object, "id")?,
            file: require_field(object, "file")?,
            line: require_field(object, "line")?,
            severity: require_field(object, "severity")?,
            claim: require_field(object, "claim")?,
            claim_hash: require_field(object, "claimHash")?,
            category: optional_field(object, "category")?,
            kind: optional_field(object, "kind")?,
            sha: require_field(object, "sha")?,
            comment_id: optional_field(object, "commentId")?,
            thread_id: optional_field(object, "threadId")?,
            status: require_field(object, "status")?,
            extra: collect_extra(
                object,
                &[
                    "id",
                    "file",
                    "line",
                    "severity",
                    "claim",
                    "claimHash",
                    "category",
                    "kind",
                    "sha",
                    "commentId",
                    "threadId",
                    "status",
                ],
            ),
        })
    }
}

impl PostedFinding {
    /// The ledger's view of the finding.
    pub fn ledger(&self) -> crate::ledger::PostedFinding {
        crate::ledger::PostedFinding {
            id: self.id.clone(),
            file: self.file.clone(),
            line: self.line,
            claim: self.claim.clone(),
            severity: self.severity.clone(),
            category: self.category.clone(),
            kind: self.kind.clone(),
            comment_id: self.comment_id,
            status: self.status.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullState {
    pub last_reviewed_sha: Option<String>,
    pub last_reviewed_at: Option<String>,
    pub last_review_id: Option<i64>,
    /// The last "review" was a dry run: nothing was posted.
    pub last_review_dry_run: Option<bool>,
    /// `approve`, `request_changes` or `comment`: after `request_changes`, new commits are reviewed unasked.
    pub last_verdict: Option<String>,
    /// The last review covered everything (the engine's `complete`): asked again about the same commit, only its
    /// findings are re-checked.
    pub last_review_complete: Option<bool>,
    /// The pull request was seen closed or merged after the last review.
    pub closed: Option<bool>,
    pub last_ack_sha: Option<String>,
    pub last_ack_at: Option<String>,
    /// The acknowledgement line used last on this pull request (not repeated next time).
    pub last_ack_line: Option<String>,
    /// Failed attempts by head commit.
    pub attempts: OrderedMap<String, u32>,
    /// The commit a "could not review" comment was posted for.
    pub gave_up_sha: Option<String>,
    /// When that comment was posted: a mention after it asks for another try of the same commit.
    pub gave_up_at: Option<String>,
    pub findings: Vec<PostedFinding>,
    pub extra: OrderedMap<String, JsonValue>,
}

impl JsonEncode for PullState {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        if let Some(ref v) = self.last_reviewed_sha {
            map.insert("lastReviewedSha".into(), v.to_json());
        }
        if let Some(ref v) = self.last_reviewed_at {
            map.insert("lastReviewedAt".into(), v.to_json());
        }
        if let Some(v) = self.last_review_id {
            map.insert("lastReviewId".into(), v.to_json());
        }
        if let Some(v) = self.last_review_dry_run {
            map.insert("lastReviewDryRun".into(), v.to_json());
        }
        if let Some(ref v) = self.last_verdict {
            map.insert("lastVerdict".into(), v.to_json());
        }
        if let Some(v) = self.last_review_complete {
            map.insert("lastReviewComplete".into(), v.to_json());
        }
        if let Some(v) = self.closed {
            map.insert("closed".into(), v.to_json());
        }
        if let Some(ref v) = self.last_ack_sha {
            map.insert("lastAckSha".into(), v.to_json());
        }
        if let Some(ref v) = self.last_ack_at {
            map.insert("lastAckAt".into(), v.to_json());
        }
        if let Some(ref v) = self.last_ack_line {
            map.insert("lastAckLine".into(), v.to_json());
        }
        map.insert("attempts".into(), self.attempts.to_json());
        if let Some(ref v) = self.gave_up_sha {
            map.insert("gaveUpSha".into(), v.to_json());
        }
        if let Some(ref v) = self.gave_up_at {
            map.insert("gaveUpAt".into(), v.to_json());
        }
        map.insert("findings".into(), self.findings.to_json());
        append_extra(&mut map, &self.extra);
        JsonValue::Object(map)
    }
}

impl JsonDecode for PullState {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            last_reviewed_sha: optional_field(object, "lastReviewedSha")?,
            last_reviewed_at: optional_field(object, "lastReviewedAt")?,
            last_review_id: optional_field(object, "lastReviewId")?,
            last_review_dry_run: optional_field(object, "lastReviewDryRun")?,
            last_verdict: optional_field(object, "lastVerdict")?,
            last_review_complete: optional_field(object, "lastReviewComplete")?,
            closed: optional_field(object, "closed")?,
            last_ack_sha: optional_field(object, "lastAckSha")?,
            last_ack_at: optional_field(object, "lastAckAt")?,
            last_ack_line: optional_field(object, "lastAckLine")?,
            attempts: optional_field_or(object, "attempts", OrderedMap::new())?,
            gave_up_sha: optional_field(object, "gaveUpSha")?,
            gave_up_at: optional_field(object, "gaveUpAt")?,
            findings: optional_field_or(object, "findings", Vec::new())?,
            extra: collect_extra(
                object,
                &[
                    "lastReviewedSha",
                    "lastReviewedAt",
                    "lastReviewId",
                    "lastReviewDryRun",
                    "lastVerdict",
                    "lastReviewComplete",
                    "closed",
                    "lastAckSha",
                    "lastAckAt",
                    "lastAckLine",
                    "attempts",
                    "gaveUpSha",
                    "gaveUpAt",
                    "findings",
                ],
            ),
        })
    }
}

/// Where reviewing one head commit stands. A review that fails counts (a rate limit, a moved head or a ban is not a
/// failure, and neither is a process stopped or killed mid-review: nothing is counted before the review ends);
/// after [`MAX_ATTEMPTS`](crate::settings::MAX_ATTEMPTS) failures the "could not review" comment is posted once and
/// the commit is given up on, until a new commit or a mention made after that comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadAttempts {
    Fresh,
    Failed(u32),
    GaveUp,
}

impl PullState {
    pub fn head_attempts(&self, head: &str) -> HeadAttempts {
        if self.gave_up_sha.as_deref() == Some(head) {
            return HeadAttempts::GaveUp;
        }
        match self.attempts.get(&head.to_string()).copied().unwrap_or(0) {
            0 => HeadAttempts::Fresh,
            failed => HeadAttempts::Failed(failed),
        }
    }

    pub fn attempt_failed(&mut self, head: &str) {
        let head_key = head.to_string();
        let next = self.attempts.get(&head_key).copied().unwrap_or(0) + 1;
        self.attempts.insert(head_key, next);
    }

    pub fn attempt_succeeded(&mut self, head: &str) {
        self.attempts.shift_remove(&head.to_string());
    }

    pub fn gave_up(&mut self, head: &str, at: String) {
        self.gave_up_sha = Some(head.to_string());
        self.gave_up_at = Some(at);
    }

    /// A mention after the "could not review" comment for `head` starts its attempts over; true when it did. A
    /// give-up recorded without its time (by an older version) is not reset, since the mention that asked for the
    /// first review could not be told apart from a new one.
    pub fn retry_after_mention(&mut self, head: &str, mention_at: Option<&str>) -> bool {
        let asked = self.head_attempts(head) == HeadAttempts::GaveUp
            && matches!((mention_at, self.gave_up_at.as_deref()), (Some(at), Some(gave_up)) if jsrt::utf16::cmp(at, gave_up).is_gt());
        if asked {
            self.gave_up_sha = None;
            self.gave_up_at = None;
            self.attempts.shift_remove(&head.to_string());
        }
        asked
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AccountState {
    pub last_poll_at: Option<String>,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
    pub poll_interval: Option<Num>,
    /// Nothing is sent for this account before this time (a rate limit).
    pub paused_until: Option<String>,
    pub last_error: Option<String>,
    pub extra: OrderedMap<String, JsonValue>,
}

impl JsonEncode for AccountState {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        if let Some(ref v) = self.last_poll_at {
            map.insert("lastPollAt".into(), v.to_json());
        }
        if let Some(ref v) = self.last_modified {
            map.insert("lastModified".into(), v.to_json());
        }
        if let Some(ref v) = self.etag {
            map.insert("etag".into(), v.to_json());
        }
        if let Some(ref v) = self.poll_interval {
            map.insert("pollInterval".into(), v.to_json());
        }
        if let Some(ref v) = self.paused_until {
            map.insert("pausedUntil".into(), v.to_json());
        }
        if let Some(ref v) = self.last_error {
            map.insert("lastError".into(), v.to_json());
        }
        append_extra(&mut map, &self.extra);
        JsonValue::Object(map)
    }
}

impl JsonDecode for AccountState {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            last_poll_at: optional_field(object, "lastPollAt")?,
            last_modified: optional_field(object, "lastModified")?,
            etag: optional_field(object, "etag")?,
            poll_interval: optional_field(object, "pollInterval")?,
            paused_until: optional_field(object, "pausedUntil")?,
            last_error: optional_field(object, "lastError")?,
            extra: collect_extra(
                object,
                &[
                    "lastPollAt",
                    "lastModified",
                    "etag",
                    "pollInterval",
                    "pausedUntil",
                    "lastError",
                ],
            ),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReviewRecord {
    pub account: String,
    pub pull: String,
    pub sha: String,
    pub at: String,
    pub outcome: String,
    pub verdict: Option<String>,
    pub findings: Option<Num>,
    pub total_ms: Option<Num>,
    /// Where the time went, by stage (the pipeline's stages, then `postMs`), in milliseconds.
    pub stages: Option<OrderedMap<String, JsonValue>>,
    pub pickup_to_post_ms: Option<Num>,
    /// From the notification's update time to the acknowledgement comment.
    pub tag_to_ack_ms: Option<Num>,
    /// From the acknowledgement comment to the posted review.
    pub ack_to_post_ms: Option<Num>,
    pub cost_usd: Option<Num>,
    pub dry_run: Option<bool>,
    pub extra: OrderedMap<String, JsonValue>,
}

impl JsonEncode for ReviewRecord {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("account".into(), self.account.to_json());
        map.insert("pull".into(), self.pull.to_json());
        map.insert("sha".into(), self.sha.to_json());
        map.insert("at".into(), self.at.to_json());
        map.insert("outcome".into(), self.outcome.to_json());
        if let Some(ref v) = self.verdict {
            map.insert("verdict".into(), v.to_json());
        }
        if let Some(ref v) = self.findings {
            map.insert("findings".into(), v.to_json());
        }
        if let Some(ref v) = self.total_ms {
            map.insert("totalMs".into(), v.to_json());
        }
        if let Some(ref v) = self.stages {
            map.insert("stages".into(), v.to_json());
        }
        if let Some(ref v) = self.pickup_to_post_ms {
            map.insert("pickupToPostMs".into(), v.to_json());
        }
        if let Some(ref v) = self.tag_to_ack_ms {
            map.insert("tagToAckMs".into(), v.to_json());
        }
        if let Some(ref v) = self.ack_to_post_ms {
            map.insert("ackToPostMs".into(), v.to_json());
        }
        if let Some(ref v) = self.cost_usd {
            map.insert("costUsd".into(), v.to_json());
        }
        if let Some(v) = self.dry_run {
            map.insert("dryRun".into(), v.to_json());
        }
        append_extra(&mut map, &self.extra);
        JsonValue::Object(map)
    }
}

impl JsonDecode for ReviewRecord {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            account: require_field(object, "account")?,
            pull: require_field(object, "pull")?,
            sha: require_field(object, "sha")?,
            at: require_field(object, "at")?,
            outcome: require_field(object, "outcome")?,
            verdict: optional_field(object, "verdict")?,
            findings: optional_field(object, "findings")?,
            total_ms: optional_field(object, "totalMs")?,
            stages: optional_field(object, "stages")?,
            pickup_to_post_ms: optional_field(object, "pickupToPostMs")?,
            tag_to_ack_ms: optional_field(object, "tagToAckMs")?,
            ack_to_post_ms: optional_field(object, "ackToPostMs")?,
            cost_usd: optional_field(object, "costUsd")?,
            dry_run: optional_field(object, "dryRun")?,
            extra: collect_extra(
                object,
                &[
                    "account",
                    "pull",
                    "sha",
                    "at",
                    "outcome",
                    "verdict",
                    "findings",
                    "totalMs",
                    "stages",
                    "pickupToPostMs",
                    "tagToAckMs",
                    "ackToPostMs",
                    "costUsd",
                    "dryRun",
                ],
            ),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DaemonInfo {
    pub pid: Num,
    pub started_at: String,
    pub engine_start_ms: Option<Num>,
    pub extra: OrderedMap<String, JsonValue>,
}

impl JsonEncode for DaemonInfo {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("pid".into(), self.pid.to_json());
        map.insert("startedAt".into(), self.started_at.to_json());
        if let Some(ref v) = self.engine_start_ms {
            map.insert("engineStartMs".into(), v.to_json());
        }
        append_extra(&mut map, &self.extra);
        JsonValue::Object(map)
    }
}

impl JsonDecode for DaemonInfo {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let object = expect_object(value)?;
        Ok(Self {
            pid: require_field(object, "pid")?,
            started_at: require_field(object, "startedAt")?,
            engine_start_ms: optional_field(object, "engineStartMs")?,
            extra: collect_extra(object, &["pid", "startedAt", "engineStartMs"]),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AutoreviewState {
    pub version: u32,
    pub accounts: OrderedMap<String, AccountState>,
    pub pulls: OrderedMap<String, PullState>,
    pub recent: Vec<ReviewRecord>,
    /// The daemon's queue as last written, for `ultron autoreview status`.
    pub queue: Option<Vec<String>>,
    /// Per `host/owner/repo`: the fates of findings posted there.
    pub lessons: Option<OrderedMap<String, Vec<Fate>>>,
    pub daemon: Option<DaemonInfo>,
}

impl JsonEncode for AutoreviewState {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("version".into(), self.version.to_json());
        map.insert("accounts".into(), self.accounts.to_json());
        map.insert("pulls".into(), self.pulls.to_json());
        map.insert("recent".into(), self.recent.to_json());
        if let Some(ref v) = self.queue {
            map.insert("queue".into(), v.to_json());
        }
        if let Some(ref v) = self.lessons {
            map.insert("lessons".into(), v.to_json());
        }
        if let Some(ref v) = self.daemon {
            map.insert("daemon".into(), v.to_json());
        }
        JsonValue::Object(map)
    }
}

impl Default for AutoreviewState {
    fn default() -> Self {
        empty_state()
    }
}

pub fn empty_state() -> AutoreviewState {
    AutoreviewState {
        version: 1,
        accounts: OrderedMap::new(),
        pulls: OrderedMap::new(),
        recent: Vec::new(),
        queue: None,
        lessons: None,
        daemon: None,
    }
}

/// The first 16 hex digits of the SHA-256 of the claim, lowercased with its whitespace collapsed.
pub fn claim_hash(claim: &str) -> String {
    let normalized = jsrt::string::flatten(&claim.to_lowercase());
    ultron_hash::sha256_hex(normalized.as_bytes())[..16].to_string()
}

fn typed<T: JsonDecode>(value: &JsonValue) -> Option<T> {
    T::from_json(value).ok()
}

fn normalize_pulls(pulls: &JsonMap) -> OrderedMap<String, PullState> {
    let mut out = OrderedMap::new();
    for (key, pull) in pulls {
        let JsonValue::Object(fields) = pull else { continue };
        let mut fields = fields.clone();
        if !matches!(fields.get("attempts"), Some(JsonValue::Object(_))) {
            fields.insert("attempts".into(), JsonValue::Object(JsonMap::new()));
        }
        if !matches!(fields.get("findings"), Some(JsonValue::Array(_))) {
            fields.insert("findings".into(), JsonValue::Array(Vec::new()));
        }
        if let Some(pull) = typed(&JsonValue::Object(fields)) {
            out.insert(key.clone(), pull);
        }
    }
    out
}

fn normalize_lessons(lessons: &JsonMap) -> OrderedMap<String, Vec<Fate>> {
    let mut out = OrderedMap::new();
    for (repo, fates) in lessons {
        if let JsonValue::Array(fates) = fates {
            out.insert(repo.clone(), fates.iter().filter_map(typed).collect());
        }
    }
    out
}

fn normalize(value: &JsonValue) -> AutoreviewState {
    let mut state = empty_state();
    let JsonValue::Object(raw) = value else { return state };
    if let Some(JsonValue::Object(accounts)) = raw.get("accounts") {
        state.accounts = accounts
            .iter()
            .filter_map(|(key, account)| typed(account).map(|account| (key.clone(), account)))
            .collect();
    }
    if let Some(JsonValue::Object(pulls)) = raw.get("pulls") {
        state.pulls = normalize_pulls(pulls);
    }
    if let Some(JsonValue::Array(recent)) = raw.get("recent") {
        state.recent = recent.iter().filter_map(typed).collect();
    }
    if let Some(JsonValue::Array(queue)) = raw.get("queue") {
        state.queue = Some(
            queue
                .iter()
                .map(|item| {
                    item.as_str()
                        .map_or_else(|| ultron_json::stringify_exact(item), String::from)
                })
                .collect(),
        );
    }
    if let Some(daemon @ JsonValue::Object(_)) = raw.get("daemon") {
        state.daemon = typed(daemon);
    }
    if let Some(JsonValue::Object(lessons)) = raw.get("lessons") {
        state.lessons = Some(normalize_lessons(lessons));
    }
    state
}

/// `JSON.stringify(value, null, 1)`.
pub fn to_json_1<T: JsonEncode>(value: &T) -> String {
    ultron_json::stringify_indented(&value.to_json(), " ")
}

fn process_lock(path: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>> = OnceLock::new();
    let mut locks = jsrt::sync::lock(LOCKS.get_or_init(Default::default));
    locks.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = locks.get(path).and_then(std::sync::Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(path.into(), Arc::downgrade(&lock));
    lock
}

/// A `proper-lockfile` lock on `lock_dir`, tried `tries` times 20 ms apart, refreshed every `update`.
fn take_lock(
    lock_dir: &str,
    stale_ms: u64,
    tries: u32,
    update: Option<Duration>,
) -> std::io::Result<config::lock::LockGuard> {
    let options = config::lock::Options {
        stale: Duration::from_millis(stale_ms),
        retry: config::lock::Retry {
            until: config::lock::Until::Tries(tries),
            ..config::lock::SYNC.retry
        },
        update,
    };
    config::lock::acquire(Path::new(lock_dir), options)
}

pub struct StateStore {
    pub path: String,
}

impl StateStore {
    pub fn new(path: &str) -> Self {
        Self { path: path.into() }
    }

    pub fn read(&self) -> AutoreviewState {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| ultron_json::parse(&text).ok())
            .map_or_else(empty_state, |value| normalize(&value))
    }

    /// Read, change and write the state under the state lock.
    pub fn update<T>(&self, change: impl FnOnce(&mut AutoreviewState) -> T) -> Result<T, Error> {
        let io = |error: std::io::Error| Error::Other(format!("{}: {error}", self.path));
        let parent = Path::new(&self.path).parent().map(|p| p.to_string_lossy().into_owned());
        if let Some(parent) = parent.filter(|p| !p.is_empty()) {
            make_private_dir(&parent).map_err(io)?;
        }
        let local = process_lock(&self.path);
        let _local = local.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _lock = match take_lock(&format!("{}.lock", self.path), STATE_STALE_MS, 51, None) {
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                return Err(Error::Other(format!("Lock file is already being held: {}", self.path)));
            }
            locked => locked.map_err(io)?,
        };
        self.write_locked(change).map_err(io)
    }

    fn write_locked<T>(&self, change: impl FnOnce(&mut AutoreviewState) -> T) -> std::io::Result<T> {
        let before = std::fs::read_to_string(&self.path).ok();
        let mut state = before
            .as_deref()
            .and_then(|text| ultron_json::parse(text).ok())
            .map_or_else(empty_state, |value| normalize(&value));
        let result = change(&mut state);
        if state.recent.len() > RECENT_LIMIT {
            state.recent.drain(..state.recent.len() - RECENT_LIMIT);
        }
        let pull_keys: Vec<String> = state.pulls.keys().cloned().collect();
        for pull_key in pull_keys {
            if let Some(pull) = state.pulls.get_mut(&pull_key) {
                let excess = pull.attempts.len().saturating_sub(MAX_ATTEMPT_SHAS);
                if excess > 0 {
                    let drop_keys: Vec<String> = pull.attempts.keys().take(excess).cloned().collect();
                    for drop_key in drop_keys {
                        pull.attempts.shift_remove(&drop_key);
                    }
                }
            }
        }
        let text = format!("{}\n", to_json_1(&state));
        if before.as_deref() == Some(text.as_str()) {
            return Ok(result);
        }
        jsrt::fs::atomic_write_mode(Path::new(&self.path), text.as_bytes(), 0o600)?;
        Ok(result)
    }

    /// Change one pull request's entry (created when missing).
    pub fn update_pull<T>(
        &self,
        key: &str,
        change: impl FnOnce(&mut PullState, &mut AutoreviewState) -> T,
    ) -> Result<T, Error> {
        self.update(|state| {
            let mut pull = state
                .pulls
                .get_mut(&key.to_string())
                .map(std::mem::take)
                .unwrap_or_default();
            let result = change(&mut pull, state);
            state.pulls.insert(key.into(), pull);
            result
        })
    }
}

/// The daemon lock of an autoreview directory: held until dropped (or [`DaemonLock::release`]).
pub struct DaemonLock {
    _lock: config::lock::LockGuard,
}

impl DaemonLock {
    pub fn release(self) {}
}

/// Take the daemon lock of an autoreview directory; fails with [`Error::DaemonRunning`] while another holds it.
pub fn acquire_daemon_lock(dir: &str) -> Result<DaemonLock, Error> {
    let io = |error: std::io::Error| Error::Other(format!("{dir}: {error}"));
    make_private_dir(dir).map_err(io)?;
    let target = Path::new(dir).join("daemon");
    if !target.exists() {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&target)
            .map_err(io)?;
    }
    let lock_dir = format!("{}.lock", target.to_string_lossy());
    match take_lock(
        &lock_dir,
        DAEMON_STALE_MS,
        1,
        Some(Duration::from_millis(DAEMON_UPDATE_MS)),
    ) {
        Ok(lock) => Ok(DaemonLock { _lock: lock }),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Err(Error::DaemonRunning(format!(
            "another ultron autoreview is already running for {dir}"
        ))),
        Err(error) => Err(io(error)),
    }
}
