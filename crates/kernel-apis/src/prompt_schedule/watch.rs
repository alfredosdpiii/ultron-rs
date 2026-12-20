//! Pinned, read-only GitHub observations. Remote prose never enters a scheduled instruction.
use crate::util::JsonExt;
use std::path::PathBuf;
use proc_shim::command::{Command, Stdio};
use std::time::{Duration, Instant};
use ultron_json::{
    JsonDecode, JsonDecodeError, JsonEncode, JsonMap, JsonValue, expect_object,
    optional_field, require_field,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchMode {
    Watch,
    Babysit,
}

impl JsonEncode for WatchMode {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Watch => JsonValue::String("watch".into()),
            Self::Babysit => JsonValue::String("babysit".into()),
        }
    }
}

impl JsonDecode for WatchMode {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        match value.as_str() {
            Some("watch") => Ok(Self::Watch),
            Some("babysit") => Ok(Self::Babysit),
            _ => Err(JsonDecodeError::new("expected watch mode")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Observation {
    Initial,
    Snapshot {
        value: JsonValue,
    },
    Failed {
        previous: Option<JsonValue>,
        count: u32,
        error: String,
    },
}

impl JsonEncode for Observation {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Initial => json!({"state": "initial"}),
            Self::Snapshot { value } => json!({"state": "snapshot", "value": value}),
            Self::Failed {
                previous,
                count,
                error,
            } => {
                let mut map = JsonMap::new();
                map.insert("state".into(), JsonValue::String("failed".into()));
                map.insert(
                    "previous".into(),
                    previous.clone().unwrap_or(JsonValue::Null),
                );
                map.insert("count".into(), JsonEncode::to_json(count));
                map.insert("error".into(), JsonValue::String(error.clone()));
                JsonValue::Object(map)
            }
        }
    }
}

impl JsonDecode for Observation {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let map = expect_object(value)?;
        let state: String = require_field(map, "state")?;
        match state.as_str() {
            "initial" => Ok(Self::Initial),
            "snapshot" => Ok(Self::Snapshot {
                value: require_field(map, "value")?,
            }),
            "failed" => Ok(Self::Failed {
                previous: optional_field(map, "previous")?,
                count: require_field(map, "count")?,
                error: require_field(map, "error")?,
            }),
            _ => Err(JsonDecodeError::new("expected observation state")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub repo: String,
    pub pr: u32,
    pub mode: WatchMode,
    pub observation: Observation,
    pub polls: u64,
    pub last_poll: Option<i64>,
}

impl Watch {
    fn encode_fields(&self, map: &mut JsonMap) {
        map.insert("repo".into(), JsonValue::String(self.repo.clone()));
        map.insert("pr".into(), JsonEncode::to_json(&self.pr));
        map.insert("mode".into(), self.mode.to_json());
        map.insert("observation".into(), self.observation.to_json());
        map.insert("polls".into(), JsonEncode::to_json(&self.polls));
        map.insert("last_poll".into(), JsonEncode::to_json(&self.last_poll));
    }

    fn decode_fields(map: &JsonMap) -> Result<Self, JsonDecodeError> {
        Ok(Self {
            repo: require_field(map, "repo")?,
            pr: require_field(map, "pr")?,
            mode: require_field(map, "mode")?,
            observation: require_field(map, "observation")?,
            polls: require_field(map, "polls")?,
            last_poll: optional_field(map, "last_poll")?,
        })
    }
}

impl JsonEncode for Watch {
    fn to_json(&self) -> JsonValue {
        let mut map = JsonMap::new();
        self.encode_fields(&mut map);
        JsonValue::Object(map)
    }
}

impl JsonDecode for Watch {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        Self::decode_fields(expect_object(value)?)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Operation {
    Loop,
    Pr(Watch),
}

impl JsonEncode for Operation {
    fn to_json(&self) -> JsonValue {
        match self {
            Self::Loop => json!({"type": "loop"}),
            Self::Pr(watch) => {
                let mut map = JsonMap::new();
                map.insert("type".into(), JsonValue::String("pr".into()));
                watch.encode_fields(&mut map);
                JsonValue::Object(map)
            }
        }
    }
}

impl JsonDecode for Operation {
    fn from_json(value: &JsonValue) -> Result<Self, JsonDecodeError> {
        let map = expect_object(value)?;
        let kind: String = require_field(map, "type")?;
        match kind.as_str() {
            "loop" => Ok(Self::Loop),
            "pr" => Ok(Self::Pr(Watch::decode_fields(map)?)),
            _ => Err(JsonDecodeError::new("expected operation type")),
        }
    }
}

/// argv-only runner; stderr is deliberately excluded from persisted errors (it may contain credentials).
#[derive(Clone)]
pub struct GitHub {
    pub executable: PathBuf,
    environment: Option<Vec<(String, String)>>,
}

impl Default for GitHub {
    fn default() -> Self {
        Self {
            executable: "gh".into(),
            environment: None,
        }
    }
}

impl GitHub {
    pub fn executable(path: impl Into<PathBuf>) -> Self {
        Self {
            executable: path.into(),
            environment: None,
        }
    }

    pub fn for_env(var: &dyn Fn(&str) -> Option<String>) -> Self {
        let environment: Vec<_> = [
            "PATH",
            "HOME",
            "GH_CONFIG_DIR",
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
        ]
        .iter()
        .filter_map(|key| var(key).map(|value| ((*key).to_string(), value)))
        .collect();
        let executable = var("PATH")
            .and_then(|path| jsrt::process::which("gh", &path))
            .unwrap_or_else(|| PathBuf::from("gh"));
        Self {
            executable,
            environment: Some(environment),
        }
    }

    fn json(&self, args: &[String], deadline: Instant) -> Result<JsonValue, String> {
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .ok_or("PR poll time limit exceeded")?;
        let mut command = Command::new(&self.executable);
        if let Some(environment) = &self.environment {
            command
                .env_clear()
                .envs(environment.iter().map(|(key, value)| (key, value)));
        }
        command
            .args(args)
            .env("GH_HOST", "github.com")
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_PAGER", "cat")
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let output = signals::child::run(
            &mut command,
            None,
            signals::child::Bound {
                timeout: Some(timeout),
                keep: Some(2 * 1024 * 1024),
                stop: signals::child::Stop {
                    group: true,
                    term_grace: None,
                },
            },
        )
        .map_err(|_| "could not start gh".to_string())?;
        if !output.success() || output.cut {
            return Err("gh request failed, timed out, or exceeded output limit".into());
        }
        std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|text| ultron_json::parse(text).ok())
            .ok_or_else(|| "gh returned invalid JSON".into())
    }

    fn fetch_thread_page(
        &self,
        owner: &str,
        repo: &str,
        pr: u32,
        cursor: Option<&str>,
        deadline: Instant,
    ) -> Result<JsonValue, String> {
        let mut args = vec![
            "api".into(),
            "--hostname".into(),
            "github.com".into(),
            "graphql".into(),
            "-f".into(),
            format!("query={THREADS}"),
            "-f".into(),
            format!("owner={owner}"),
            "-f".into(),
            format!("repo={repo}"),
            "-F".into(),
            format!("number={pr}"),
        ];
        if let Some(cursor) = cursor {
            args.extend(["-f".into(), format!("after={cursor}")]);
        }
        let response = self.json(&args, deadline)?;
        if response
            .get("errors")
            .is_some_and(|e| e.as_array().is_none_or(|e| !e.is_empty()))
        {
            return Err("GitHub GraphQL errors".into());
        }
        Ok(response
            .at("data")
            .at("repository")
            .at("pullRequest")
            .at("reviewThreads")
            .clone())
    }

    fn fetch_review_threads(
        &self,
        owner: &str,
        repo: &str,
        pr: u32,
        deadline: Instant,
    ) -> Result<Vec<JsonValue>, String> {
        let mut threads = Vec::new();
        let mut cursors = std::collections::HashSet::new();
        let mut cursor = None;
        // ponytail: cap at 100 pages; fail visibly rather than silently ignore a truncated PR.
        for _ in 0..100 {
            let page =
                self.fetch_thread_page(owner, repo, pr, cursor.as_deref(), deadline)?;
            collect_unresolved_threads(&page, &mut threads)?;
            match next_thread_cursor(&page, &mut cursors)? {
                None => return Ok(threads),
                Some(next) => cursor = Some(next),
            }
        }
        Err("review thread pagination limit exceeded".into())
    }

    pub fn poll(&self, watch: &Watch) -> Result<JsonValue, String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let view = self.json(
            &[
                "pr".into(),
                "view".into(),
                watch.pr.to_string(),
                "--repo".into(),
                format!("https://github.com/{}", watch.repo),
                "--json".into(),
                concat!(
                    "state,mergeable,mergeStateStatus,reviewDecision,",
                    "statusCheckRollup,headRefOid,reviews",
                )
                .into(),
            ],
            deadline,
        )?;
        validate_view(&view)?;
        if view.at("state").as_str() != Some("OPEN") {
            return snapshot(view, Vec::new());
        }
        let (owner, repo) = watch
            .repo
            .split_once('/')
            .ok_or("invalid pinned repository")?;
        let threads = self.fetch_review_threads(owner, repo, watch.pr, deadline)?;
        snapshot(view, threads)
    }
}

fn collect_unresolved_threads(
    page: &JsonValue,
    threads: &mut Vec<JsonValue>,
) -> Result<(), String> {
    let nodes = page
        .at("nodes")
        .as_array()
        .ok_or("missing review threads")?;
    for node in nodes {
        let id = node.at("id").as_str().ok_or("missing thread id")?;
        let resolved = node
            .at("isResolved")
            .as_bool()
            .ok_or("missing thread resolution")?;
        let count = node
            .at("comments")
            .at("totalCount")
            .as_u64()
            .ok_or("missing thread comment count")?;
        if !resolved {
            threads.push(json!({"id": id, "comments": count}));
        }
    }
    Ok(())
}

fn next_thread_cursor(
    page: &JsonValue,
    cursors: &mut std::collections::HashSet<String>,
) -> Result<Option<String>, String> {
    match page.at("pageInfo").at("hasNextPage").as_bool() {
        Some(false) => Ok(None),
        Some(true) => {
            let next = page
                .at("pageInfo")
                .at("endCursor")
                .as_str()
                .filter(|c| !c.is_empty())
                .ok_or("missing review thread cursor")?
                .to_string();
            if !cursors.insert(next.clone()) {
                return Err("repeated review thread cursor".into());
            }
            Ok(Some(next))
        }
        None => Err("missing review thread pagination".into()),
    }
}

const THREADS: &str = concat!(
    "query($owner:String!,$repo:String!,$number:Int!,$after:String){",
    "repository(owner:$owner,name:$repo){",
    "pullRequest(number:$number){",
    "reviewThreads(first:100,after:$after){",
    "pageInfo{hasNextPage endCursor}",
    "nodes{id isResolved comments(first:1){totalCount}}",
    "}}}}",
);

pub fn repository(repo: &str) -> Result<(), String> {
    let pieces: Vec<_> = repo.split('/').collect();
    if pieces.len() != 2
        || pieces.iter().any(|p| {
            p.is_empty()
                || p.len() > 100
                || p.starts_with(['-', '.'])
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return Err("watch repository must be owner/repo on github.com".into());
    }
    Ok(())
}

fn validate_view(view: &JsonValue) -> Result<(), String> {
    if !matches!(
        view.at("state").as_str(),
        Some("OPEN" | "CLOSED" | "MERGED")
    ) || view.at("headRefOid").as_str().is_none_or(str::is_empty)
        || view.at("mergeable").as_str().is_none()
        || view.at("mergeStateStatus").as_str().is_none()
        || view.at("reviewDecision").as_str().is_none()
        || view.get("statusCheckRollup").is_none()
        || !(view.at("statusCheckRollup").is_array()
            || view.at("statusCheckRollup").is_null())
        || !view.at("reviews").is_array()
    {
        return Err("incomplete PR status from gh".into());
    }
    Ok(())
}

fn parse_checks(view: &JsonValue) -> Result<Vec<JsonValue>, String> {
    let mut checks = Vec::new();
    for check in view
        .at("statusCheckRollup")
        .as_array()
        .into_iter()
        .flatten()
    {
        if check
            .at("name")
            .as_str()
            .or_else(|| check.at("context").as_str())
            .is_none()
            || (check.at("status").as_str().is_none()
                && check.at("state").as_str().is_none())
        {
            return Err("incomplete CI check from gh".into());
        }
        checks.push(json!({
            "name": check.at("name"),
            "context": check.at("context"),
            "status": check.at("status"),
            "conclusion": check.at("conclusion"),
            "state": check.at("state"),
            "id": check
                .at("detailsUrl")
                .as_str()
                .or_else(|| check.at("targetUrl").as_str()),
        }));
    }
    Ok(checks)
}

fn check_passed(check: &JsonValue) -> bool {
    check.at("state").as_str() == Some("SUCCESS")
        || (check.at("status").as_str() == Some("COMPLETED")
            && matches!(
                check.at("conclusion").as_str(),
                Some("SUCCESS" | "NEUTRAL" | "SKIPPED")
            ))
}

fn is_pr_ready(view: &JsonValue, threads: &[JsonValue], checks: &[JsonValue]) -> bool {
    view.at("state").as_str() == Some("OPEN")
        && view.at("mergeable").as_str() == Some("MERGEABLE")
        && view.at("mergeStateStatus").as_str() == Some("CLEAN")
        && matches!(view.at("reviewDecision").as_str(), Some("APPROVED" | ""))
        && threads.is_empty()
        && checks.iter().all(check_passed)
}

fn snapshot(view: JsonValue, threads: Vec<JsonValue>) -> Result<JsonValue, String> {
    let checks = parse_checks(&view)?;
    let reviews: Vec<_> = view
        .at("reviews")
        .as_array()
        .ok_or("missing reviews")?
        .iter()
        .map(|review| {
            json!({
                "id": review.at("id"),
                "author": review.at("author").at("login"),
                "state": review.at("state"),
                "submittedAt": review.at("submittedAt"),
                "commit": review.at("commit").at("oid"),
            })
        })
        .collect();
    let ready = is_pr_ready(&view, &threads, &checks);
    Ok(normalize(
        json!({"state": view.at("state"), "head": view.at("headRefOid"),
        "mergeable": view.at("mergeable"), "mergeState": view.at("mergeStateStatus"),
        "reviewDecision": view.at("reviewDecision"), "checks": checks, "reviews": reviews,
        "unresolvedThreads": threads, "ready": ready}),
    ))
}

fn normalize(value: JsonValue) -> JsonValue {
    match value {
        JsonValue::Array(items) => {
            let mut items: Vec<_> = items.into_iter().map(normalize).collect();
            items.sort_by_cached_key(JsonValue::to_string);
            items.dedup();
            items.into()
        }
        JsonValue::Object(items) => {
            let mut items: Vec<_> = items.into_iter().collect();
            items.sort_by(|a, b| a.0.cmp(&b.0));
            JsonValue::Object(items.into_iter().map(|(k, v)| (k, normalize(v))).collect())
        }
        other => other,
    }
}

impl Watch {
    fn observe_ok(&self, value: JsonValue) -> (Observation, bool, bool) {
        let terminal = value.at("state").as_str() != Some("OPEN")
            || (self.mode == WatchMode::Babysit
                && value.at("ready").as_bool() == Some(true));
        let wake = match &self.observation {
            Observation::Initial => self.mode == WatchMode::Babysit || terminal,
            Observation::Snapshot { value: old } => *old != value,
            Observation::Failed { .. } => true,
        };
        (Observation::Snapshot { value }, wake, terminal)
    }

    fn observe_err(&self, error: String) -> (Observation, bool, bool) {
        let (previous, count) = match &self.observation {
            Observation::Initial => (None, 1),
            Observation::Snapshot { value } => (Some(value.clone()), 1),
            Observation::Failed {
                previous, count, ..
            } => (previous.clone(), count + 1),
        };
        let next = Observation::Failed {
            previous,
            count,
            error,
        };
        (next, count == 1 || count >= 3, count >= 3)
    }

    /// Reduce one fetched observation. Returns whether to wake and whether monitoring ends.
    pub fn observe(&mut self, result: Result<JsonValue, String>, now: i64) -> (bool, bool) {
        self.polls += 1;
        self.last_poll = Some(now);
        let (next, wake, done) = match result {
            Ok(value) => self.observe_ok(value),
            Err(error) => self.observe_err(error),
        };
        self.observation = next;
        (wake, done)
    }
}
