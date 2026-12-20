use std::sync::Arc;

use ai::OrderedMap;
use ultron_json::{JsonEncode, JsonMap, JsonValue, impl_json_struct};
use ultron_regex::Regex;

use crate::runner::Env;

/// What a GitHub call (or the work around it) failed with.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// GitHub asked us to wait: nothing is sent for this account before `resume_at` (epoch ms).
    RateLimit {
        message: String,
        resume_at: f64,
    },
    /// Any other API failure; status 0 when `gh` produced no HTTP response.
    GitHub {
        message: String,
        status: u16,
    },
    /// The pull request's head is no longer the commit that was to be reviewed (`StaleHeadError`).
    StaleHead(String),
    /// Another `ultron autoreview run` holds the agent directory (`DaemonRunningError`).
    DaemonRunning(String),
    Other(String),
}

impl Error {
    pub fn message(&self) -> &str {
        match self {
            Error::RateLimit { message, .. } | Error::GitHub { message, .. } => message,
            Error::StaleHead(message) | Error::DaemonRunning(message) | Error::Other(message) => message,
        }
    }

    pub(super) fn is_transient_transport(&self) -> bool {
        match self {
            Error::GitHub { status: 0, message } => message.contains("error connecting to"),
            Error::GitHub { status: 502..=504, .. } => true,
            _ => false,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for Error {}

fn js_array_number(items: &[JsonValue]) -> f64 {
    match items {
        [] => 0.0,
        [one] if !one.is_object() && !one.is_array() => js_value_number(Some(one)),
        _ => f64::NAN,
    }
}

/// `Number(value)` of a JSON value (undefined: NaN).
pub fn js_value_number(value: Option<&JsonValue>) -> f64 {
    match value {
        None | Some(JsonValue::Object(_)) => f64::NAN,
        Some(JsonValue::Null) => 0.0,
        Some(JsonValue::Bool(b)) => f64::from(u8::from(*b)),
        Some(JsonValue::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(JsonValue::String(s)) => jsrt::number::parse(s),
        Some(JsonValue::Array(items)) => js_array_number(items),
    }
}

/// An id read with `Number(...)`: integral values, else 0.
pub fn id_of(value: Option<&JsonValue>) -> i64 {
    let n = js_value_number(value);
    if n.is_finite() && n.fract() == 0.0 { n as i64 } else { 0 }
}

/// `typeof value === "string" ? value : ""`.
pub fn text(value: Option<&JsonValue>) -> String {
    match value {
        Some(JsonValue::String(s)) => s.clone(),
        _ => String::new(),
    }
}

pub(super) fn login(value: Option<&JsonValue>) -> String {
    text(value.and_then(|value| value.get("login")))
}

pub(super) fn items(value: Option<&JsonValue>) -> Vec<JsonValue> {
    match value {
        Some(JsonValue::Array(items)) => items.clone(),
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PullRef {
    pub host: String,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl_json_struct!(PullRef {
    required host: "host",
    required owner: "owner",
    required repo: "repo",
    required number: "number",
});

impl PullRef {
    pub fn new(host: &str, owner: &str, repo: &str, number: u64) -> Self {
        Self {
            host: host.into(),
            owner: owner.into(),
            repo: repo.into(),
            number,
        }
    }
}

pub fn pull_key(r: &PullRef) -> String {
    format!("{}/{}/{}#{}", r.host, r.owner, r.repo, r.number)
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApiOutput {
    pub status: u16,
    pub headers: OrderedMap<String, String>,
    pub text: String,
}

impl_json_struct!(ApiOutput {
    required status: "status",
    required headers: "headers",
    required text: "text",
});

/// Split `gh api -i` output into the status, the headers and the body.
pub fn parse_api_output(stdout: &str) -> ApiOutput {
    let status_line = Regex::new(r"^HTTP/[0-9.]+ ([0-9]{3})[^\n]*\r?\n").expect("static pattern");
    let Some(found) = status_line.captures(stdout) else {
        return ApiOutput {
            status: 0,
            headers: OrderedMap::new(),
            text: stdout.into(),
        };
    };
    let whole = found.get(0).expect("full match").as_str();
    let rest = &stdout[whole.len()..];
    let end = Regex::new(r"^\r?\n|\r?\n\r?\n").expect("static pattern").find(rest);
    let head = end.map_or(rest, |end| &rest[..end.start()]);
    let mut headers = OrderedMap::new();
    for line in Regex::new(r"\r?\n").expect("static pattern").split(head) {
        if let Some(colon) = line.find(':').filter(|colon| *colon > 0) {
            headers.insert(
                jsrt::string::trim(&line[..colon]).to_lowercase(),
                jsrt::string::trim(&line[colon + 1..]).to_string(),
            );
        }
    }
    ApiOutput {
        status: found.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0),
        headers,
        text: end.map_or(String::new(), |end| rest[end.end()..].to_string()),
    }
}

/// `https://api.github.com/repos/o/r/pulls/7` (or `.../issues/7`, or a web URL) as a PullRef.
pub fn pull_ref_from_url(url: &str, host: &str) -> Option<PullRef> {
    static PATTERN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"/([^/]+)/([^/]+)/(?:pulls|pull|issues)/([0-9]+)(?:[/?#][^\n\r\u{2028}\u{2029}]*)?$")
            .expect("static pattern")
    });
    let found = PATTERN.captures(url)?;
    Some(PullRef::new(
        host,
        found.get(1)?.as_str(),
        found.get(2)?.as_str(),
        found.get(3)?.as_str().parse().ok()?,
    ))
}

/// `owner/repo#N` or a pull request URL.
pub fn parse_pull_target(target: &str, default_host: &str) -> Option<PullRef> {
    static SHORT: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9_.-]+)/([A-Za-z0-9_.-]+)#([0-9]+)$").expect("static pattern")
    });
    if let Some(found) = SHORT.captures(target) {
        return Some(PullRef::new(
            default_host,
            found.get(1)?.as_str(),
            found.get(2)?.as_str(),
            found.get(3)?.as_str().parse().ok()?,
        ));
    }
    static URL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^https?://([^/]+)/([^/]+)/([^/]+)/pull/([0-9]+)(?:[/?#][^\n\r\u{2028}\u{2029}]*)?$")
            .expect("static pattern")
    });
    let found = URL.captures(target)?;
    Some(PullRef::new(
        found.get(1)?.as_str(),
        found.get(2)?.as_str(),
        found.get(3)?.as_str(),
        found.get(4)?.as_str().parse().ok()?,
    ))
}

pub const NOTIFICATION_REASONS: [&str; 3] = ["review_requested", "mention", "team_mention"];

#[derive(Debug, Clone, PartialEq)]
pub struct ApiResponse {
    pub status: u16,
    pub headers: OrderedMap<String, String>,
    pub text: String,
    pub body: Option<JsonValue>,
}

impl_json_struct!(ApiResponse {
    required status: "status",
    required headers: "headers",
    required text: "text",
    optional body: "body",
});

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequest {
    pub number: u64,
    pub title: String,
    pub body: String,
    /// `open` or `closed`.
    pub state: String,
    pub merged: bool,
    pub merged_at: Option<String>,
    pub draft: bool,
    pub author: String,
    /// A GitHub App (Dependabot, Renovate, ...): `user.type` is `Bot`, or the login ends in `[bot]`.
    pub author_is_bot: bool,
    pub head_sha: String,
    pub base_sha: String,
    pub base_ref: String,
    pub url: String,
    pub created_at: String,
    pub updated_at: String,
    pub requested_reviewers: Vec<String>,
    pub requested_teams: Vec<String>,
    /// The commit a merge made on the base branch (squash, merge or rebase); a cherry-pick's source.
    pub merge_commit_sha: Option<String>,
    /// The repository's default branch; empty when GitHub did not say.
    pub default_branch: String,
    /// Added and removed lines, as GitHub counts them: how large the review will be.
    pub additions: u64,
    pub deletions: u64,
}

impl JsonEncode for PullRequest {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("number".into(), self.number.to_json());
        map.insert("title".into(), self.title.to_json());
        map.insert("body".into(), self.body.to_json());
        map.insert("state".into(), self.state.to_json());
        map.insert("merged".into(), self.merged.to_json());
        map.insert("draft".into(), self.draft.to_json());
        map.insert("author".into(), self.author.to_json());
        map.insert("authorIsBot".into(), self.author_is_bot.to_json());
        map.insert("headSha".into(), self.head_sha.to_json());
        map.insert("baseSha".into(), self.base_sha.to_json());
        map.insert("baseRef".into(), self.base_ref.to_json());
        map.insert("url".into(), self.url.to_json());
        map.insert("createdAt".into(), self.created_at.to_json());
        if !self.updated_at.is_empty() {
            map.insert("updatedAt".into(), self.updated_at.to_json());
        }
        map.insert("requestedReviewers".into(), self.requested_reviewers.to_json());
        map.insert("requestedTeams".into(), self.requested_teams.to_json());
        if let Some(ref sha) = self.merge_commit_sha {
            map.insert("mergeCommitSha".into(), sha.to_json());
        }
        if !self.default_branch.is_empty() {
            map.insert("defaultBranch".into(), self.default_branch.to_json());
        }
        if self.additions != 0 {
            map.insert("additions".into(), self.additions.to_json());
        }
        if self.deletions != 0 {
            map.insert("deletions".into(), self.deletions.to_json());
        }
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub id: i64,
    pub user: String,
    pub state: String,
    pub commit_id: String,
    pub submitted_at: String,
    pub body: String,
}

impl_json_struct!(Review {
    required id: "id",
    required user: "user",
    required state: "state",
    required commit_id: "commitId",
    required submitted_at: "submittedAt",
    required body: "body",
});

#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    pub id: i64,
    pub user: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    /// Review comments only.
    pub path: Option<String>,
    pub line: Option<i64>,
    pub review_id: Option<i64>,
    /// The comment this one replies to in its review thread (review comments only).
    pub in_reply_to: Option<i64>,
}

impl_json_struct!(Comment {
    required id: "id",
    required user: "user",
    required body: "body",
    required created_at: "createdAt",
    required updated_at: "updatedAt",
    optional path: "path",
    optional line: "line",
    optional review_id: "reviewId",
    optional in_reply_to: "inReplyTo",
});

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewThread {
    pub id: String,
    pub resolved: bool,
    pub thumbs_up: u32,
    pub thumbs_down: u32,
    pub replies: u32,
}

impl_json_struct!(ReviewThread {
    required id: "id",
    required resolved: "resolved",
    required thumbs_up: "thumbsUp",
    required thumbs_down: "thumbsDown",
    required replies: "replies",
});

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewCommentInput {
    pub path: String,
    pub line: i64,
    pub side: String,
    pub start_line: Option<i64>,
    pub start_side: Option<String>,
    pub body: String,
}

impl_json_struct!(ReviewCommentInput {
    required path: "path",
    required line: "line",
    required side: "side",
    optional start_line: "start_line",
    optional start_side: "start_side",
    required body: "body",
});

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewInput {
    pub commit_id: String,
    /// `APPROVE`, `REQUEST_CHANGES` or `COMMENT`.
    pub event: String,
    pub body: String,
    pub comments: Vec<ReviewCommentInput>,
}

impl_json_struct!(ReviewInput {
    required commit_id: "commit_id",
    required event: "event",
    required body: "body",
    required comments: "comments",
});

#[derive(Debug, Clone, PartialEq)]
pub struct NotifiedPull {
    pub pull: PullRef,
    pub reason: String,
    pub updated_at: String,
}

impl JsonEncode for NotifiedPull {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("host".into(), self.pull.host.to_json());
        map.insert("owner".into(), self.pull.owner.to_json());
        map.insert("repo".into(), self.pull.repo.to_json());
        map.insert("number".into(), self.pull.number.to_json());
        map.insert("reason".into(), self.reason.to_json());
        map.insert("updatedAt".into(), self.updated_at.to_json());
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NotificationPage {
    pub not_modified: bool,
    pub pulls: Vec<NotifiedPull>,
    pub last_modified: Option<String>,
    pub etag: Option<String>,
    /// Seconds GitHub asks to wait between polls (`X-Poll-Interval`).
    pub poll_interval: Option<jsrt::json::Num>,
}

impl JsonEncode for NotificationPage {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("notModified".into(), self.not_modified.to_json());
        map.insert("pulls".into(), self.pulls.to_json());
        if let Some(ref value) = self.last_modified {
            map.insert("lastModified".into(), value.to_json());
        }
        if let Some(ref value) = self.etag {
            map.insert("etag".into(), value.to_json());
        }
        if let Some(ref value) = self.poll_interval {
            map.insert("pollInterval".into(), value.to_json());
        }
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone, Default)]
pub struct RequestOptions {
    pub headers: Vec<(String, String)>,
    pub body: Option<JsonValue>,
    pub allow: Vec<u16>,
}

impl RequestOptions {
    pub(super) fn is_transient_failure(&self, method: &str, path: &str, error: &Error) -> bool {
        let retryable = method.eq_ignore_ascii_case("GET")
            || (method.eq_ignore_ascii_case("POST") && self.is_readonly_graphql(path));
        retryable && error.is_transient_transport()
    }

    fn is_readonly_graphql(&self, path: &str) -> bool {
        if path != "graphql" {
            return false;
        }
        let Some(query) = self
            .body
            .as_ref()
            .and_then(|value| value.get("query"))
            .and_then(JsonValue::as_str)
        else {
            return false;
        };
        let trimmed = query.trim_start();
        let Some(rest) = trimmed
            .get(..5)
            .filter(|prefix| prefix.eq_ignore_ascii_case("query"))
            .map(|_| &trimmed[5..])
        else {
            return false;
        };
        rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_whitespace() || matches!(c, '{' | '('))
    }
}

pub type EnvSource = Arc<dyn Fn() -> Result<Env, Error> + Send + Sync>;
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
pub(super) type SleepFn = Arc<dyn Fn(u64) + Send + Sync>;
