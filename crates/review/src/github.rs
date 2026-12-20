//! GitHub as autoreview uses it (`autoreview/github.ts`): REST and GraphQL through `gh api -i`, authenticated per
//! account by the child's environment. Responses are requested with their headers, so conditional requests (ETag,
//! If-Modified-Since), `X-Poll-Interval` and rate limits (`Retry-After`, `X-RateLimit-Reset`) are honoured.
//!
//! Known differences from the TypeScript, outside recorded behaviour:
//! - Ids (`Number(item.id)`) that are not integers read as 0 (JavaScript kept NaN or the fraction); a pull request
//!   number past `u64` is not a pull request reference.
//! - A `null` entry in `requested_teams` or `errors` reads as empty (JavaScript threw a TypeError).
//! - Request bodies are written by serde_json (JavaScript's JSON.stringify differs only for non-integral numbers).

mod types;

pub use types::{
    ApiOutput, ApiResponse, Clock, Comment, EnvSource, Error, NOTIFICATION_REASONS, NotificationPage, NotifiedPull,
    PullRef, PullRequest, RequestOptions, Review, ReviewCommentInput, ReviewInput, ReviewThread, id_of,
    js_value_number, parse_api_output, parse_pull_target, pull_key, pull_ref_from_url, text,
};

use std::sync::Arc;
use std::time::Duration;

use ai::OrderedMap;
use ultron_json::{JsonEncode, JsonMap, JsonValue as Value};
use ultron_regex::Regex;

use crate::accounts::Account;
#[cfg(test)]
use crate::runner::Env;
use crate::runner::{RunOptions, Runner};
use types::{SleepFn, items, login};

const TRANSIENT_BACKOFF_MS: [u64; 3] = [500, 1_500, 3_000];
const MAX_FAILED_LOG_FETCHES: usize = 3;

/// One account's view of GitHub.
#[derive(Clone)]
pub struct GitHub {
    pub account: Account,
    runner: Arc<dyn Runner>,
    env: EnvSource,
    now: Clock,
    sleep: SleepFn,
}

const THREADS_QUERY: &str = "query($owner:String!,$repo:String!,$number:Int!,$after:String){repository(owner:$owner,name:$repo){pullRequest(number:$number){reviewThreads(first:100,after:$after){pageInfo{hasNextPage endCursor}nodes{id isResolved comments(first:1){totalCount nodes{databaseId reactionGroups{content reactors{totalCount}}}}}}}}}";
/// The review threads as notes for the knowledge graph: who said what where, and whether it was addressed. Its own
/// query: [`THREADS_QUERY`] is the TypeScript reviewer's, replayed from fixtures.
const NOTES_QUERY: &str = "query($owner:String!,$repo:String!,$number:Int!,$after:String){repository(owner:$owner,name:$repo){pullRequest(number:$number){reviewThreads(first:100,after:$after){pageInfo{hasNextPage endCursor}nodes{isResolved isOutdated path line originalLine comments(first:1){nodes{author{__typename login} body url createdAt}}}}}}}";
const RESOLVE_MUTATION: &str =
    "mutation($threadId:ID!){resolveReviewThread(input:{threadId:$threadId}){thread{id isResolved}}}";

impl GitHub {
    pub fn new(runner: Arc<dyn Runner>, account: Account, env: EnvSource, now: Option<Clock>) -> Self {
        Self {
            account,
            runner,
            env,
            now: now.unwrap_or_else(|| Arc::new(jsrt::date::now_ms)),
            sleep: Arc::new(|ms| std::thread::sleep(Duration::from_millis(ms))),
        }
    }

    fn base(r: &PullRef) -> String {
        format!("repos/{}/{}", r.owner, r.repo)
    }

    /// One API request, retrying transient `GET` and read-only GraphQL connect and 502/503/504 failures with bounded backoff.
    /// Fails with [`Error::RateLimit`] when GitHub says to wait, [`Error::GitHub`] otherwise.
    pub fn request(&self, method: &str, path: &str, options: &RequestOptions) -> Result<ApiResponse, Error> {
        let mut argv: Vec<String> = [
            "gh",
            "api",
            "-i",
            "--method",
            method,
            "--hostname",
            &self.account.host,
            path,
        ]
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
        for (name, value) in &options.headers {
            argv.push("-H".into());
            argv.push(format!("{name}: {value}"));
        }
        if options.body.is_some() {
            argv.push("--input".into());
            argv.push("-".into());
        }
        let run = RunOptions {
            env: (self.env)()?,
            input: options.body.as_ref().map(ultron_json::stringify_exact),
            ..RunOptions::default()
        };
        for attempt in 0..=TRANSIENT_BACKOFF_MS.len() {
            match self.request_once(method, path, options, &argv, &run) {
                Ok(response) => return Ok(response),
                Err(error) => {
                    let Some(&delay_ms) = TRANSIENT_BACKOFF_MS.get(attempt) else {
                        return Err(error);
                    };
                    if !options.is_transient_failure(method, path, &error) {
                        return Err(error);
                    }
                    (self.sleep)(delay_ms);
                }
            }
        }
        unreachable!("retry loop always returns on the final attempt")
    }

    fn request_once(
        &self,
        method: &str,
        path: &str,
        options: &RequestOptions,
        argv: &[String],
        run: &RunOptions,
    ) -> Result<ApiResponse, Error> {
        let result = self.runner.run(argv, run);
        let parsed = parse_api_output(&result.stdout);
        if parsed.status == 0 {
            let detail = if result.stderr.is_empty() {
                &result.stdout
            } else {
                &result.stderr
            };
            return Err(Error::GitHub {
                message: format!(
                    "gh api {method} {path} failed: {}",
                    jsrt::utf16::head(jsrt::string::trim(detail), 300)
                ),
                status: 0,
            });
        }
        let body = if jsrt::string::trim(&parsed.text).is_empty() {
            None
        } else {
            ultron_json::parse(&parsed.text).ok()
        };
        let response = ApiResponse {
            status: parsed.status,
            headers: parsed.headers,
            text: parsed.text,
            body,
        };
        if response.status < 400 || options.allow.contains(&response.status) {
            return Ok(response);
        }
        let message = Some(text(response.body.as_ref().and_then(|body| body.get("message"))))
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| format!("HTTP {}", response.status));
        if let Some(resume_at) = self.resume_at(response.status, &response.headers, &message) {
            return Err(Error::RateLimit {
                message: format!("GitHub rate limit: {message}"),
                resume_at,
            });
        }
        let full = format!("GitHub {method} {path}: {} {message}", response.status);
        Err(Error::GitHub {
            message: jsrt::utf16::head(&full, 400).to_string(),
            status: response.status,
        })
    }

    fn header_resume_at(headers: &OrderedMap<String, String>, now: f64) -> Option<f64> {
        let header = |name: &str| headers.get(&name.to_string()).map_or(f64::NAN, |value| jsrt::number::parse(value));
        let retry_after = header("retry-after");
        if retry_after.is_finite() && retry_after > 0.0 {
            return Some(now + retry_after * 1000.0);
        }
        if headers.get(&String::from("x-ratelimit-remaining")).map(String::as_str) == Some("0") {
            let reset = header("x-ratelimit-reset");
            if reset.is_finite() && reset > 0.0 {
                return Some((now + 1000.0).max(reset * 1000.0));
            }
        }
        None
    }

    /// When a 403 or 429 is a rate limit: the time to resume at.
    fn resume_at(&self, status: u16, headers: &OrderedMap<String, String>, message: &str) -> Option<f64> {
        if status != 403 && status != 429 {
            return None;
        }
        let now = (self.now)() as f64;
        if let Some(at) = Self::header_resume_at(headers, now) {
            return Some(at);
        }
        let lower = message.to_lowercase();
        if status == 429 || lower.contains("rate limit") || lower.contains("abuse") {
            return Some(now + 60_000.0);
        }
        None
    }

    fn get(&self, path: &str) -> Result<ApiResponse, Error> {
        self.request("GET", path, &RequestOptions::default())
    }

    fn post(&self, path: &str, body: Value) -> Result<ApiResponse, Error> {
        self.request(
            "POST",
            path,
            &RequestOptions {
                body: Some(body),
                ..RequestOptions::default()
            },
        )
    }

    /// Every page of a list endpoint (100 per page, at most `max_pages`).
    pub fn list(&self, path: &str, max_pages: u32) -> Result<Vec<Value>, Error> {
        let mut out = Vec::new();
        let separator = if path.contains('?') { "&" } else { "?" };
        for page in 1..=max_pages {
            let response = self.get(&format!("{path}{separator}per_page=100&page={page}"))?;
            let found = items(response.body.as_ref());
            let full = found.len() >= 100;
            out.extend(found);
            if !full {
                break;
            }
        }
        Ok(out)
    }

    /// Notifications about pull requests this account was asked to review or was mentioned on.
    pub fn notifications(
        &self,
        since: &str,
        last_modified: Option<&str>,
        etag: Option<&str>,
    ) -> Result<NotificationPage, Error> {
        let mut headers = Vec::new();
        if let Some(etag) = etag.filter(|etag| !etag.is_empty()) {
            headers.push(("If-None-Match".to_string(), etag.to_string()));
        } else if let Some(last) = last_modified.filter(|last| !last.is_empty()) {
            headers.push(("If-Modified-Since".to_string(), last.to_string()));
        }
        let response = self.request(
            "GET",
            &format!(
                "notifications?all=true&per_page=50&since={}",
                jsrt::uri::encode_component(since)
            ),
            &RequestOptions {
                headers,
                allow: vec![304],
                ..RequestOptions::default()
            },
        )?;
        let interval = response
            .headers
            .get(&String::from("x-poll-interval"))
            .map_or(f64::NAN, |v| jsrt::number::parse(v));
        let header = |name: &str| response.headers.get(&name.to_string()).filter(|value| !value.is_empty()).cloned();
        let poll_interval = (interval.is_finite() && interval > 0.0).then_some(jsrt::json::Num(interval));
        if response.status == 304 {
            return Ok(NotificationPage {
                not_modified: true,
                pulls: Vec::new(),
                last_modified: header("last-modified").or(last_modified.filter(|v| !v.is_empty()).map(String::from)),
                etag: header("etag").or(etag.filter(|v| !v.is_empty()).map(String::from)),
                poll_interval,
            });
        }
        let mut pulls = Vec::new();
        for item in items(response.body.as_ref()) {
            let subject = item.get("subject");
            let reason = text(item.get("reason"));
            if text(subject.and_then(|s| s.get("type"))) != "PullRequest"
                || !NOTIFICATION_REASONS.contains(&reason.as_str())
            {
                continue;
            }
            if let Some(pull) = pull_ref_from_url(&text(subject.and_then(|s| s.get("url"))), &self.account.host) {
                pulls.push(NotifiedPull {
                    pull,
                    reason,
                    updated_at: text(item.get("updated_at")),
                });
            }
        }
        Ok(NotificationPage {
            not_modified: false,
            pulls,
            last_modified: header("last-modified"),
            etag: header("etag"),
            poll_interval,
        })
    }

    /// Pull requests matching a search query.
    pub fn search(&self, query: &str) -> Result<Vec<PullRef>, Error> {
        Ok(self
            .search_with_authors(query)?
            .into_iter()
            .map(|(found, _)| found)
            .collect())
    }

    /// [`GitHub::search`] with each pull request's author (empty when the result names none).
    pub fn search_with_authors(&self, query: &str) -> Result<Vec<(PullRef, String)>, Error> {
        let response = self.get(&format!(
            "search/issues?per_page=50&sort=updated&order=desc&q={}",
            jsrt::uri::encode_component(query)
        ))?;
        let mut out = Vec::new();
        for item in items(response.body.as_ref().and_then(|body| body.get("items"))) {
            let url = format!(
                "{}/pulls/{}",
                text(item.get("repository_url")),
                jsrt::value::string(item.get("number"))
            );
            if let Some(found) = pull_ref_from_url(&url, &self.account.host)
                && item.get("pull_request").is_some()
            {
                out.push((found, login(item.get("user"))));
            }
        }
        Ok(out)
    }

    pub fn pull(&self, r: &PullRef) -> Result<PullRequest, Error> {
        let response = self.get(&format!("{}/pulls/{}", Self::base(r), r.number))?;
        let item = response.body.unwrap_or_else(|| Value::Object(JsonMap::new()));
        let head = item.get("head");
        let base = item.get("base");
        let author = login(item.get("user"));
        let bot = Regex::new(r"(?i)\[bot\]$").expect("static pattern");
        Ok(PullRequest {
            number: r.number,
            title: text(item.get("title")),
            body: text(item.get("body")),
            state: if item.get("state").and_then(Value::as_str) == Some("open") {
                "open"
            } else {
                "closed"
            }
            .into(),
            merged: item.get("merged") == Some(&Value::Bool(true))
                || matches!(item.get("merged_at"), Some(Value::String(_))),
            merged_at: Some(text(item.get("merged_at"))).filter(|at| !at.is_empty()),
            draft: item.get("draft") == Some(&Value::Bool(true)),
            author_is_bot: item
                .get("user")
                .and_then(|user| user.get("type"))
                .and_then(Value::as_str)
                == Some("Bot")
                || bot.is_match(&author),
            author,
            head_sha: text(head.and_then(|h| h.get("sha"))),
            base_sha: text(base.and_then(|b| b.get("sha"))),
            base_ref: text(base.and_then(|b| b.get("ref"))),
            url: text(item.get("html_url")),
            created_at: text(item.get("created_at")),
            updated_at: text(item.get("updated_at")),
            requested_reviewers: items(item.get("requested_reviewers"))
                .iter()
                .map(|v| login(Some(v)))
                .collect(),
            requested_teams: items(item.get("requested_teams"))
                .iter()
                .map(|team| text(team.get("slug")))
                .collect(),
            merge_commit_sha: Some(text(item.get("merge_commit_sha"))).filter(|sha| !sha.is_empty()),
            default_branch: text(
                base.and_then(|b| b.get("repo"))
                    .and_then(|repo| repo.get("default_branch")),
            ),
            additions: item.get("additions").and_then(Value::as_u64).unwrap_or(0),
            deletions: item.get("deletions").and_then(Value::as_u64).unwrap_or(0),
        })
    }

    /// The pull request's diff as GitHub computes it (merge base to head).
    pub fn pull_diff(&self, r: &PullRef) -> Result<String, Error> {
        let response = self.request(
            "GET",
            &format!("{}/pulls/{}", Self::base(r), r.number),
            &RequestOptions {
                headers: vec![("Accept".into(), "application/vnd.github.v3.diff".into())],
                ..RequestOptions::default()
            },
        )?;
        Ok(response.text)
    }

    pub fn reviews(&self, r: &PullRef) -> Result<Vec<Review>, Error> {
        let found = self.list(&format!("{}/pulls/{}/reviews", Self::base(r), r.number), 5)?;
        Ok(found
            .iter()
            .map(|item| Review {
                id: id_of(item.get("id")),
                user: login(item.get("user")),
                state: text(item.get("state")),
                commit_id: text(item.get("commit_id")),
                submitted_at: text(item.get("submitted_at")),
                body: text(item.get("body")),
            })
            .collect())
    }

    fn comment(item: &Value) -> Comment {
        let number = |key: &str| match item.get(key) {
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            _ => None,
        };
        let created = text(item.get("created_at"));
        let updated = text(item.get("updated_at"));
        Comment {
            id: id_of(item.get("id")),
            user: login(item.get("user")),
            body: text(item.get("body")),
            updated_at: if updated.is_empty() { created.clone() } else { updated },
            created_at: created,
            path: match item.get("path") {
                Some(Value::String(path)) => Some(path.clone()),
                _ => None,
            },
            line: number("line").or_else(|| number("original_line")),
            review_id: number("pull_request_review_id"),
            in_reply_to: number("in_reply_to_id"),
        }
    }

    /// Comments on the pull request's conversation.
    pub fn issue_comments(&self, r: &PullRef) -> Result<Vec<Comment>, Error> {
        let found = self.list(&format!("{}/issues/{}/comments", Self::base(r), r.number), 5)?;
        Ok(found.iter().map(Self::comment).collect())
    }

    /// Inline review comments on the pull request.
    pub fn review_comments(&self, r: &PullRef) -> Result<Vec<Comment>, Error> {
        let found = self.list(&format!("{}/pulls/{}/comments", Self::base(r), r.number), 5)?;
        Ok(found.iter().map(Self::comment).collect())
    }

    /// When this account was last asked to review the pull request (ISO time), from the issue's events.
    pub fn last_review_request_at(&self, r: &PullRef) -> Result<Option<String>, Error> {
        let events = self.list(&format!("{}/issues/{}/events", Self::base(r), r.number), 5)?;
        let me = self.account.login.to_lowercase();
        let mut latest: Option<String> = None;
        for event in events {
            if event.get("event").and_then(Value::as_str) != Some("review_requested") {
                continue;
            }
            if login(event.get("requested_reviewer")).to_lowercase() != me {
                continue;
            }
            let at = text(event.get("created_at"));
            if latest
                .as_ref()
                .is_none_or(|latest| jsrt::utf16::cmp(&at, latest).is_gt())
            {
                latest = Some(at);
            }
        }
        Ok(latest)
    }

    /// Who last asked this account for a review of the pull request, directly or through `team` (a requested team
    /// it is a member of): the latest `review_requested` event's actor, with its time. `None` when no event says.
    pub fn last_review_requester(&self, r: &PullRef, team: Option<&str>) -> Result<Option<(String, String)>, Error> {
        let events = self.list(&format!("{}/issues/{}/events", Self::base(r), r.number), 5)?;
        let me = self.account.login.to_lowercase();
        let mut latest: Option<(String, String)> = None;
        for event in events {
            if event.get("event").and_then(Value::as_str) != Some("review_requested") {
                continue;
            }
            let direct = login(event.get("requested_reviewer")).to_lowercase() == me;
            let slug = text(event.get("requested_team").and_then(|team| team.get("slug")));
            let through_team = team.is_some_and(|team| !slug.is_empty() && slug.eq_ignore_ascii_case(team));
            if !direct && !through_team {
                continue;
            }
            let at = text(event.get("created_at"));
            if latest
                .as_ref()
                .is_none_or(|(known, _)| jsrt::utf16::cmp(&at, known).is_gt())
            {
                latest = Some((at, login(event.get("actor"))));
            }
        }
        Ok(latest.filter(|(_, actor)| !actor.is_empty()))
    }

    /// Whether this account is an active member of a team of the repository's organization; `None` when the
    /// membership cannot be read (the token lacks `read:org`, or the team is not visible).
    pub fn in_team(&self, org: &str, slug: &str) -> Result<Option<bool>, Error> {
        let path = format!("orgs/{org}/teams/{slug}/memberships/{}", self.account.login);
        let options = RequestOptions {
            allow: vec![404],
            ..RequestOptions::default()
        };
        match self.request("GET", &path, &options) {
            Ok(response) if response.status == 404 => Ok(Some(false)),
            Ok(response) => Ok(Some(
                response
                    .body
                    .as_ref()
                    .and_then(|body| body.get("state"))
                    .and_then(Value::as_str)
                    == Some("active"),
            )),
            Err(error @ Error::RateLimit { .. }) => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// Whether this account may push to the repository (false when that cannot be read).
    pub fn can_push(&self, r: &PullRef) -> Result<bool, Error> {
        match self.get(&Self::base(r)) {
            Ok(response) => {
                let permissions = response.body.as_ref().and_then(|body| body.get("permissions"));
                let set = |key: &str| permissions.and_then(|p| p.get(key)) == Some(&Value::Bool(true));
                Ok(set("push") || set("admin") || set("maintain"))
            }
            Err(error @ Error::RateLimit { .. }) => Err(error),
            Err(_) => Ok(false),
        }
    }

    fn failed_check_detail(name: &str, run: &Value) -> Option<String> {
        let output = run.get("output")?;
        let title = text(output.get("title"));
        let summary = text(output.get("summary"));
        let excerpt: String = [title, summary]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(": ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if excerpt.is_empty() {
            return None;
        }
        let clipped: String = excerpt.chars().take(200).collect();
        Some(format!("{name}: {clipped}"))
    }

    fn extract_job_log_excerpt(raw: &str, max_chars: usize) -> Option<String> {
        const MARKERS: [&str; 10] = [
            "error",
            "fail",
            "exception",
            "traceback",
            "modulenotfounderror",
            "referenceerror",
            "eresolve",
            "heap out of memory",
            "assertionerror",
            "panic",
        ];
        const TAIL: usize = 12;
        let timestamp = Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z\s?").expect("timestamp regex");
        let ansi = Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("ansi regex");
        let lines: Vec<String> = raw
            .lines()
            .map(|line| {
                let line = ansi.replace_all(line, "");
                timestamp.replace_all(&line, "").trim().to_string()
            })
            .filter(|line| !line.is_empty() && !line.starts_with("##[group]") && !line.starts_with("##[endgroup]"))
            .collect();
        if lines.is_empty() {
            return None;
        }
        let tail_start = lines.len().saturating_sub(TAIL);
        let mut picked: Vec<&str> = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let lower = line.to_lowercase();
            if (index >= tail_start || MARKERS.iter().any(|marker| lower.contains(marker)))
                && !picked.contains(&line.as_str())
            {
                picked.push(line);
            }
        }
        Some(picked.join(" | ").chars().take(max_chars).collect())
    }

    fn failed_job_log_detail(&self, r: &PullRef, name: &str, run: &Value) -> Result<Option<String>, Error> {
        let id = id_of(run.get("id"));
        if id <= 0 {
            return Ok(None);
        }
        match self.get(&format!("{}/actions/jobs/{id}/logs", Self::base(r))) {
            Ok(response) => {
                Ok(Self::extract_job_log_excerpt(&response.text, 600).map(|excerpt| format!("{name}: {excerpt}")))
            }
            Err(error @ Error::RateLimit { .. }) => Err(error),
            Err(_) => Ok(None),
        }
    }

    fn format_check_summary(passed: usize, pending: usize, failed: &[String], details: &[String]) -> String {
        let mut parts = vec![format!("{passed} passed")];
        if !failed.is_empty() {
            let shown: Vec<&str> = failed.iter().take(5).map(String::as_str).collect();
            parts.push(format!("{} failed ({})", failed.len(), shown.join(", ")));
        }
        if pending > 0 {
            parts.push(format!("{pending} pending"));
        }
        let mut summary = parts.join(", ");
        if !details.is_empty() {
            summary.push_str("\nFailed check details:\n- ");
            summary.push_str(&details.join("\n- "));
        }
        summary
    }

    /// One line on the head commit's CI checks, or `None` when there are none or they cannot be read. Failed checks
    /// without an output summary (GitHub Actions jobs) get an excerpt of their job log, for at most
    /// `MAX_FAILED_LOG_FETCHES` of them.
    pub fn check_summary(&self, r: &PullRef, sha: &str) -> Result<Option<String>, Error> {
        let response = match self.get(&format!("{}/commits/{sha}/check-runs?per_page=100", Self::base(r))) {
            Ok(response) => response,
            Err(error @ Error::RateLimit { .. }) => return Err(error),
            Err(_) => return Ok(None),
        };
        let runs = items(response.body.as_ref().and_then(|body| body.get("check_runs")));
        if runs.is_empty() {
            return Ok(None);
        }
        let (mut passed, mut pending) = (0, 0);
        let mut failed: Vec<String> = Vec::new();
        let mut details: Vec<String> = Vec::new();
        let mut log_fetches: usize = 0;
        for run in runs {
            if run.get("status").and_then(Value::as_str) != Some("completed") {
                pending += 1;
            } else if ["success", "neutral", "skipped"].contains(&text(run.get("conclusion")).as_str()) {
                passed += 1;
            } else {
                let name = text(run.get("name"));
                if details.len() < 5 {
                    let mut detail = Self::failed_check_detail(&name, &run);
                    if detail.is_none() && log_fetches < MAX_FAILED_LOG_FETCHES && id_of(run.get("id")) > 0 {
                        log_fetches += 1;
                        detail = self.failed_job_log_detail(r, &name, &run)?;
                    }
                    details.extend(detail);
                }
                failed.push(name);
            }
        }
        Ok(Some(Self::format_check_summary(passed, pending, &failed, &details)))
    }

    /// Post a comment on the pull request's conversation; returns its id.
    pub fn post_comment(&self, r: &PullRef, body: &str) -> Result<i64, Error> {
        let mut payload = JsonMap::new();
        payload.insert("body".into(), Value::String(body.to_string()));
        let response = self.post(
            &format!("{}/issues/{}/comments", Self::base(r), r.number),
            Value::Object(payload),
        )?;
        Ok(id_of(response.body.as_ref().and_then(|body| body.get("id"))))
    }

    /// Post a review in one request; returns its id.
    pub fn post_review(&self, r: &PullRef, review: &ReviewInput) -> Result<i64, Error> {
        let body = review.to_json();
        let response = self.post(&format!("{}/pulls/{}/reviews", Self::base(r), r.number), body)?;
        Ok(id_of(response.body.as_ref().and_then(|body| body.get("id"))))
    }

    /// Dismiss a review (this account's own, whose block a later review lifted), with the reason shown on it.
    pub fn dismiss_review(&self, r: &PullRef, review_id: i64, message: &str) -> Result<(), Error> {
        let mut payload = JsonMap::new();
        payload.insert("message".into(), Value::String(message.to_string()));
        payload.insert("event".into(), Value::String("DISMISS".into()));
        self.request(
            "PUT",
            &format!("{}/pulls/{}/reviews/{review_id}/dismissals", Self::base(r), r.number),
            &RequestOptions {
                body: Some(Value::Object(payload)),
                ..RequestOptions::default()
            },
        )
        .map(|_| ())
    }

    /// The inline comments GitHub kept of a posted review.
    pub fn comments_of_review(&self, r: &PullRef, review_id: i64) -> Result<Vec<Comment>, Error> {
        let path = format!("{}/pulls/{}/reviews/{review_id}/comments", Self::base(r), r.number);
        Ok(self.list(&path, 5)?.iter().map(Self::comment).collect())
    }

    /// Post one inline comment outside a review; returns its id.
    pub fn post_review_comment(
        &self,
        r: &PullRef,
        commit_id: &str,
        comment: &ReviewCommentInput,
    ) -> Result<i64, Error> {
        let mut target = JsonMap::new();
        target.insert("commit_id".into(), Value::String(commit_id.to_string()));
        if let Value::Object(fields) = comment.to_json() {
            for (k, v) in fields {
                target.insert(k, v);
            }
        }
        let response = self.post(
            &format!("{}/pulls/{}/comments", Self::base(r), r.number),
            Value::Object(target),
        )?;
        Ok(id_of(response.body.as_ref().and_then(|body| body.get("id"))))
    }

    pub fn graphql(&self, query: &str, variables: Value) -> Result<Value, Error> {
        let mut payload = JsonMap::new();
        payload.insert("query".into(), Value::String(query.to_string()));
        payload.insert("variables".into(), variables);
        let response = self.post("graphql", Value::Object(payload))?;
        let body = response.body.unwrap_or_else(|| Value::Object(JsonMap::new()));
        if let Some(Value::Array(errors)) = body.get("errors")
            && let Some(first) = errors.first()
        {
            let message = format!("GitHub GraphQL: {}", text(first.get("message")));
            return Err(Error::GitHub {
                message: jsrt::utf16::head(&message, 300).to_string(),
                status: 200,
            });
        }
        Ok(match body.get("data") {
            None | Some(Value::Null) => Value::Object(JsonMap::new()),
            Some(data) => data.clone(),
        })
    }

    /// Review threads by the database id of their first comment: id, resolved, the reactions on that comment and
    /// the replies.
    pub fn review_threads(&self, r: &PullRef) -> Result<OrderedMap<i64, ReviewThread>, Error> {
        let mut out = OrderedMap::new();
        let mut after = Value::Null;
        for _ in 0..10 {
            let mut vars = JsonMap::new();
            vars.insert("owner".into(), r.owner.to_json());
            vars.insert("repo".into(), r.repo.to_json());
            vars.insert("number".into(), r.number.to_json());
            vars.insert("after".into(), after.clone());
            let data = self.graphql(THREADS_QUERY, Value::Object(vars))?;
            let threads = data
                .get("repository")
                .and_then(|repo| repo.get("pullRequest"))
                .and_then(|pull| pull.get("reviewThreads"))
                .filter(|threads| !threads.is_null())
                .cloned()
                .unwrap_or_else(|| Value::Object(JsonMap::new()));
            for node in items(threads.get("nodes")) {
                let comments = node
                    .get("comments")
                    .filter(|c| !c.is_null())
                    .cloned()
                    .unwrap_or_else(|| Value::Object(JsonMap::new()));
                let first = comments.get("nodes").and_then(|nodes| nodes.get_index(0)).cloned();
                let (Some(first), Some(Value::String(id))) = (first, node.get("id")) else {
                    continue;
                };
                let Some(Value::Number(database_id)) = first.get("databaseId") else {
                    continue;
                };
                let reactions = |content: &str| -> u32 {
                    items(first.get("reactionGroups"))
                        .iter()
                        .find(|group| group.get("content").and_then(Value::as_str) == Some(content))
                        .and_then(|group| group.get("reactors"))
                        .and_then(|reactors| reactors.get("totalCount"))
                        .and_then(Value::as_f64)
                        .map_or(0, |count| count as u32)
                };
                let replies = comments
                    .get("totalCount")
                    .and_then(Value::as_f64)
                    .map_or(0, |total| (total - 1.0).max(0.0) as u32);
                let key = database_id
                    .as_i64()
                    .unwrap_or_else(|| database_id.as_f64().unwrap_or(0.0) as i64);
                out.insert(
                    key,
                    ReviewThread {
                        id: id.clone(),
                        resolved: node.get("isResolved") == Some(&Value::Bool(true)),
                        thumbs_up: reactions("THUMBS_UP"),
                        thumbs_down: reactions("THUMBS_DOWN"),
                        replies,
                    },
                );
            }
            let page = threads.get("pageInfo");
            match (
                page.and_then(|p| p.get("hasNextPage")),
                page.and_then(|p| p.get("endCursor")),
            ) {
                (Some(Value::Bool(true)), Some(Value::String(cursor))) => after = Value::String(cursor.clone()),
                _ => break,
            }
        }
        Ok(out)
    }

    /// The review threads of a pull request as knowledge-graph notes: the first comment of each, `addressed` when
    /// the thread was resolved, `outdated` when only a later commit changed its lines, else `open`.
    pub fn review_notes(&self, r: &PullRef) -> Result<Vec<knowledge::Note>, Error> {
        let mut out = Vec::new();
        let mut after = Value::Null;
        for _ in 0..10 {
            let mut vars = JsonMap::new();
            vars.insert("owner".into(), r.owner.to_json());
            vars.insert("repo".into(), r.repo.to_json());
            vars.insert("number".into(), r.number.to_json());
            vars.insert("after".into(), after.clone());
            let data = self.graphql(NOTES_QUERY, Value::Object(vars))?;
            let threads = data
                .get("repository")
                .and_then(|repo| repo.get("pullRequest"))
                .and_then(|pull| pull.get("reviewThreads"))
                .filter(|threads| !threads.is_null())
                .cloned()
                .unwrap_or_else(|| Value::Object(JsonMap::new()));
            for node in items(threads.get("nodes")) {
                let Some(first) = node
                    .get("comments")
                    .and_then(|comments| comments.get("nodes"))
                    .and_then(|nodes| nodes.get_index(0))
                else {
                    continue;
                };
                let (path, url) = (text(node.get("path")), text(first.get("url")));
                if path.is_empty() || url.is_empty() {
                    continue;
                }
                let flag = |name: &str| node.get(name) == Some(&Value::Bool(true));
                let line = node
                    .get("line")
                    .and_then(Value::as_i64)
                    .or_else(|| node.get("originalLine").and_then(Value::as_i64));
                out.push(knowledge::Note {
                    pull: r.number as i64,
                    path,
                    line,
                    author: first
                        .get("author")
                        .and_then(|author| author.get("login"))
                        .and_then(Value::as_str)
                        .unwrap_or("ghost")
                        .to_string(),
                    body: text(first.get("body")),
                    url,
                    at: text(first.get("createdAt")),
                    state: if flag("isResolved") {
                        "addressed"
                    } else if flag("isOutdated") {
                        "outdated"
                    } else {
                        "open"
                    }
                    .into(),
                    human: first
                        .get("author")
                        .and_then(|author| author.get("__typename"))
                        .and_then(Value::as_str)
                        == Some("User"),
                    missed: false,
                });
            }
            let page = threads.get("pageInfo");
            match (
                page.and_then(|p| p.get("hasNextPage")),
                page.and_then(|p| p.get("endCursor")),
            ) {
                (Some(Value::Bool(true)), Some(Value::String(cursor))) => after = Value::String(cursor.clone()),
                _ => break,
            }
        }
        Ok(out)
    }

    /// The numbers of a repository's closed pull requests, most recently updated first.
    pub fn closed_pulls(&self, owner: &str, repo: &str, max_pages: u32) -> Result<Vec<u64>, Error> {
        let pulls = self.list(
            &format!("repos/{owner}/{repo}/pulls?state=closed&sort=updated&direction=desc"),
            max_pages,
        )?;
        Ok(pulls
            .iter()
            .filter_map(|pull| pull.get("number").and_then(Value::as_u64))
            .collect())
    }

    /// The merged pull requests that brought commit `sha` into a branch.
    pub fn commit_pulls(&self, owner: &str, repo: &str, sha: &str) -> Result<Vec<u64>, Error> {
        let pulls = self.list(&format!("repos/{owner}/{repo}/commits/{sha}/pulls"), 1)?;
        Ok(pulls
            .iter()
            .filter(|pull| pull.get("merged_at").is_some_and(|at| !at.is_null()))
            .filter_map(|pull| pull.get("number").and_then(Value::as_u64))
            .collect())
    }

    pub fn resolve_thread(&self, thread_id: &str) -> Result<(), Error> {
        let mut vars = JsonMap::new();
        vars.insert("threadId".into(), Value::String(thread_id.to_string()));
        self.graphql(RESOLVE_MUTATION, Value::Object(vars))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::runner::RunResult;

    struct QueueRunner {
        replies: Mutex<VecDeque<RunResult>>,
        attempts: Mutex<usize>,
        argvs: Mutex<Vec<String>>,
    }

    impl Runner for QueueRunner {
        fn run(&self, argv: &[String], _options: &RunOptions) -> RunResult {
            *self.attempts.lock().expect("attempts") += 1;
            self.argvs.lock().expect("argvs").push(argv.join(" "));
            self.replies
                .lock()
                .expect("replies")
                .pop_front()
                .expect("scripted reply")
        }
    }

    fn ok_reply() -> RunResult {
        RunResult {
            code: 0,
            stdout: "HTTP/2.0 200 OK\r\n\r\n{\"ok\":true}".into(),
            stderr: String::new(),
        }
    }

    fn connect_err_reply() -> RunResult {
        RunResult {
            code: 1,
            stdout: String::new(),
            stderr: "error connecting to api.github.com\ncheck your internet connection".into(),
        }
    }

    fn status_reply(status: u16, body: &str) -> RunResult {
        RunResult {
            code: 1,
            stdout: format!("HTTP/2.0 {status} Error\r\n\r\n{body}"),
            stderr: format!("gh: HTTP {status}"),
        }
    }

    fn make_client(replies: Vec<RunResult>) -> (GitHub, Arc<QueueRunner>, Arc<Mutex<Vec<u64>>>) {
        let runner = Arc::new(QueueRunner {
            replies: Mutex::new(replies.into()),
            attempts: Mutex::new(0),
            argvs: Mutex::new(Vec::new()),
        });
        let sleeps = Arc::new(Mutex::new(Vec::new()));
        let recorded = sleeps.clone();
        let mut client = GitHub::new(
            runner.clone(),
            Account::new("bot", "github.com"),
            Arc::new(|| Ok(Env::new())),
            Some(Arc::new(|| 1_791_108_000_000)),
        );
        client.sleep = Arc::new(move |ms| recorded.lock().expect("sleeps").push(ms));
        (client, runner, sleeps)
    }

    #[test]
    fn get_retries_connect_errors_until_success_or_exhaustion() {
        for failures in 0..=TRANSIENT_BACKOFF_MS.len() {
            let mut replies = vec![connect_err_reply(); failures];
            replies.push(ok_reply());
            let (client, runner, sleeps) = make_client(replies);
            let response = client
                .request("GET", "repos/o/r/pulls/1", &RequestOptions::default())
                .expect("should recover within retry budget");
            assert_eq!(response.status, 200);
            assert_eq!(*runner.attempts.lock().expect("attempts"), failures + 1);
            assert_eq!(*sleeps.lock().expect("sleeps"), TRANSIENT_BACKOFF_MS[..failures]);
        }

        let total_attempts = TRANSIENT_BACKOFF_MS.len() + 1;
        let (client, runner, sleeps) = make_client(vec![connect_err_reply(); total_attempts]);
        let error = client
            .request("GET", "repos/o/r/pulls/1", &RequestOptions::default())
            .expect_err("should fail after exhausting retries");
        assert!(matches!(error, Error::GitHub { status: 0, .. }));
        assert_eq!(*runner.attempts.lock().expect("attempts"), total_attempts);
        assert_eq!(*sleeps.lock().expect("sleeps"), TRANSIENT_BACKOFF_MS);
    }

    #[test]
    fn get_retries_502_503_504_but_not_500_404_or_429() {
        for status in [502, 503, 504] {
            let (client, runner, sleeps) = make_client(vec![status_reply(status, "upstream"), ok_reply()]);
            let response = client
                .request("GET", "notifications", &RequestOptions::default())
                .expect("gateway error should retry");
            assert_eq!(response.status, 200);
            assert_eq!(*runner.attempts.lock().expect("attempts"), 2);
            assert_eq!(*sleeps.lock().expect("sleeps"), vec![500]);
        }

        for status in [500, 404, 429] {
            let reply = status_reply(status, "{\"message\":\"err\"}");
            let (client, runner, sleeps) = make_client(vec![reply]);
            let result = client.request("GET", "repos/o/r/pulls/1", &RequestOptions::default());
            assert!(result.is_err(), "status {status} should fail immediately");
            assert_eq!(*runner.attempts.lock().expect("attempts"), 1);
            assert!(sleeps.lock().expect("sleeps").is_empty());
        }
    }

    #[test]
    fn stops_retrying_when_later_attempt_hits_non_transient_error() {
        let (client, runner, sleeps) = make_client(vec![
            connect_err_reply(),
            status_reply(404, "{\"message\":\"Not Found\"}"),
        ]);
        let error = client
            .request("GET", "repos/o/r/pulls/1", &RequestOptions::default())
            .expect_err("404 after transient failure should stop immediately");
        assert!(matches!(error, Error::GitHub { status: 404, .. }));
        assert_eq!(*runner.attempts.lock().expect("attempts"), 2);
        assert_eq!(*sleeps.lock().expect("sleeps"), vec![500]);
    }

    #[test]
    fn non_get_never_retries_transient_errors() {
        for reply in [connect_err_reply(), status_reply(503, "busy")] {
            let (client, runner, sleeps) = make_client(vec![reply]);
            let result = client.request("POST", "repos/o/r/pulls/1/reviews", &RequestOptions::default());
            assert!(result.is_err());
            assert_eq!(*runner.attempts.lock().expect("attempts"), 1);
            assert!(sleeps.lock().expect("sleeps").is_empty());
        }
    }

    fn json_reply(body: &Value) -> RunResult {
        RunResult {
            code: 0,
            stdout: format!("HTTP/2.0 200 OK\r\n\r\n{}", ultron_json::stringify_exact(body)),
            stderr: String::new(),
        }
    }

    fn text_reply(body: &str) -> RunResult {
        RunResult {
            code: 0,
            stdout: format!("HTTP/2.0 200 OK\r\nContent-Type: text/plain\r\n\r\n{body}"),
            stderr: String::new(),
        }
    }

    fn pull() -> PullRef {
        pull_ref_from_url("https://api.github.com/repos/o/r/pulls/1", "github.com").expect("pull ref")
    }

    const JEST_LOG: &str = "2026-12-14T10:00:00.1234567Z ##[group]Run npm test\n\
        2026-12-14T10:00:01.1234567Z \x1b[36;1mnpm test\x1b[0m\n\
        2026-12-14T10:00:01.2234567Z ##[endgroup]\n\
        2026-12-14T10:00:02.0000000Z \n\
        2026-12-14T10:00:03.0000000Z \x1b[31mReferenceError: ResizeObserver is not defined\x1b[0m\n\
        2026-12-14T10:00:04.0000000Z ##[error]Process completed with exit code 1.\n";

    #[test]
    fn job_log_excerpt_strips_noise_and_keeps_errors_and_tail() {
        let excerpt = GitHub::extract_job_log_excerpt(JEST_LOG, 600).expect("excerpt");
        assert_eq!(
            excerpt,
            "npm test | ReferenceError: ResizeObserver is not defined | ##[error]Process completed with exit code 1.",
            "timestamps, ANSI codes, blank lines and group markers are dropped"
        );

        let mut long = String::from("2026-12-14T10:00:00.0000000Z ModuleNotFoundError: No module named 'foo'\n");
        for i in 0..40 {
            long.push_str(&format!("2026-12-14T10:00:01.0000000Z step {i}\n"));
        }
        let excerpt = GitHub::extract_job_log_excerpt(&long, 600).expect("excerpt");
        assert!(
            excerpt.starts_with("ModuleNotFoundError: No module named 'foo' | step 28"),
            "{excerpt}"
        );
        assert!(
            !excerpt.contains("step 27 "),
            "only the last 12 lines form the tail: {excerpt}"
        );
        assert!(excerpt.ends_with("step 39"));

        let dup = "Error: boom\nError: boom\n";
        assert_eq!(
            GitHub::extract_job_log_excerpt(dup, 600).as_deref(),
            Some("Error: boom")
        );

        let clipped = GitHub::extract_job_log_excerpt(JEST_LOG, 20).expect("excerpt");
        assert_eq!(clipped.chars().count(), 20, "excerpt is clipped to max_chars");

        assert_eq!(
            GitHub::extract_job_log_excerpt("2026-12-14T10:00:00.0000000Z \n##[group]x\n\n", 600),
            None
        );
    }

    #[test]
    fn check_summary_reads_job_log_for_failed_actions_job_without_output() {
        let runs = ultron_json::parse(
            r#"{ "check_runs": [
            { "id": 42, "name": "test", "status": "completed", "conclusion": "failure",
              "output": { "title": null, "summary": null } },
            { "id": 7, "name": "lint", "status": "completed", "conclusion": "success" }
        ]}"#,
        )
        .expect("runs json");
        let (client, runner, _) = make_client(vec![json_reply(&runs), text_reply(JEST_LOG)]);
        let summary = client.check_summary(&pull(), "abc").expect("summary").expect("some");
        assert!(
            summary.contains("Failed check details:\n- test: npm test | ReferenceError: ResizeObserver is not defined"),
            "{summary}"
        );
        let argvs = runner.argvs.lock().expect("argvs");
        assert_eq!(argvs.len(), 2);
        assert!(argvs[1].contains("repos/o/r/actions/jobs/42/logs"), "{}", argvs[1]);
    }

    #[test]
    fn check_summary_survives_missing_logs_and_caps_log_fetches() {
        let failed: Vec<Value> = (1..=5)
            .map(|id| {
                let mut m = JsonMap::new();
                m.insert("id".into(), id.to_json());
                m.insert("name".into(), Value::String(format!("job{id}")));
                m.insert("status".into(), Value::String("completed".into()));
                m.insert("conclusion".into(), Value::String("failure".into()));
                Value::Object(m)
            })
            .collect();
        let mut runs_map = JsonMap::new();
        runs_map.insert("check_runs".into(), Value::Array(failed));
        let not_found = || status_reply(404, "{\"message\":\"Not Found\"}");
        let (client, runner, _) = make_client(vec![
            json_reply(&Value::Object(runs_map)),
            not_found(),
            text_reply("Error: job2 broke"),
            not_found(),
        ]);
        let summary = client.check_summary(&pull(), "abc").expect("summary").expect("some");
        assert_eq!(
            summary,
            "0 passed, 5 failed (job1, job2, job3, job4, job5)\nFailed check details:\n- job2: Error: job2 broke"
        );
        assert_eq!(
            *runner.attempts.lock().expect("attempts"),
            4,
            "one check-runs read and at most 3 log reads"
        );
    }

    #[test]
    fn graphql_read_queries_retry_transient_connect_and_gateway_errors() {
        for (query, failure) in [
            (THREADS_QUERY, connect_err_reply()),
            (NOTES_QUERY, status_reply(503, "busy")),
            ("  QUERY { viewer { login } }", connect_err_reply()),
        ] {
            let ok = json_reply(&ultron_json::parse(r#"{"data":{"ok":true}}"#).expect("ok json"));
            let (client, runner, sleeps) = make_client(vec![failure, ok]);
            let data = client
                .graphql(query, Value::Object(JsonMap::new()))
                .expect("read-only GraphQL query should retry transient failure");
            assert_eq!(data, ultron_json::parse(r#"{"ok":true}"#).expect("expected json"));
            assert_eq!(*runner.attempts.lock().expect("attempts"), 2);
            assert_eq!(*sleeps.lock().expect("sleeps"), vec![500]);
        }
    }

    #[test]
    fn graphql_mutations_and_non_graphql_posts_never_retry() {
        let mut resolve_body = JsonMap::new();
        resolve_body.insert("query".into(), Value::String(RESOLVE_MUTATION.into()));
        let mut mutation_body = JsonMap::new();
        mutation_body.insert("query".into(), Value::String("  MUTATION { noop }".into()));
        let mut vars_body = JsonMap::new();
        vars_body.insert("variables".into(), Value::Object(JsonMap::new()));
        let mut query_body = JsonMap::new();
        query_body.insert("query".into(), Value::String("query { x }".into()));
        for (path, body, failure) in [
            ("graphql", Some(Value::Object(resolve_body)), connect_err_reply()),
            ("graphql", Some(Value::Object(mutation_body)), status_reply(503, "busy")),
            ("graphql", Some(Value::Object(vars_body)), connect_err_reply()),
            ("graphql", None, connect_err_reply()),
            (
                "repos/o/r/pulls/1/reviews",
                Some(Value::Object(query_body)),
                connect_err_reply(),
            ),
        ] {
            let (client, runner, sleeps) = make_client(vec![failure]);
            let options = RequestOptions {
                body,
                ..RequestOptions::default()
            };
            let result = client.request("POST", path, &options);
            assert!(result.is_err(), "POST {path} should not retry");
            assert_eq!(*runner.attempts.lock().expect("attempts"), 1);
            assert!(sleeps.lock().expect("sleeps").is_empty());
        }
    }

    #[test]
    fn pull_parses_merged_at_without_serializing_it() {
        let (client, _, _) = make_client(vec![
            json_reply(
                &ultron_json::parse(
                    r#"{
                "number": 1,
                "state": "closed",
                "merged": true,
                "merged_at": "2026-12-15T10:00:00Z"
            }"#,
                )
                .expect("merged json"),
            ),
            json_reply(
                &ultron_json::parse(
                    r#"{
                "number": 1,
                "state": "open",
                "merged": false,
                "merged_at": null
            }"#,
                )
                .expect("open json"),
            ),
        ]);
        let merged = client.pull(&pull()).expect("merged pull");
        assert_eq!(merged.merged_at.as_deref(), Some("2026-12-15T10:00:00Z"));
        let serialized = merged.to_json();
        assert!(serialized.get("mergedAt").is_none(), "{serialized:?}");
        assert!(serialized.get("merged_at").is_none(), "{serialized:?}");

        let open = client.pull(&pull()).expect("open pull");
        assert_eq!(open.merged_at, None);
    }
}
