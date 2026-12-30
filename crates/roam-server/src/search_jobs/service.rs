use crate::identity::{AuthSession, PersonRole, wall_now_ms};
use crate::session::{
    HistoryEntry, SessionAccessAction, SessionAccessEvaluator, SessionStatus, SessionWorkspaceError,
    SessionWorkspaceManager,
};
use roam_data::index::{
    BranchInfo, ConversationSource, DEFAULT_SEARCH_LIMIT, IndexableEntry, MAX_SEARCH_LIMIT, RepairReport,
    SearchIndexError, SearchIndexStatus, SearchIndexStore, SearchPage, SearchQuery, compute_branch_lineage,
    entry_on_lineage, format_entry_ref,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

pub const DEFAULT_CONTEXT_SEARCH_LIMIT: usize = 10;
pub const MAX_CONTEXT_SEARCH_LIMIT: usize = 20;
pub const MAX_CONTEXT_READ_ITEMS: usize = 20;
pub const MAX_CONTEXT_AROUND: usize = 5;
pub const MAX_CONTEXT_RANGE_LIMIT: usize = 50;
pub const MAX_CONTEXT_TAIL_COUNT: usize = 20;
pub const MAX_CONTEXT_READ_CHARS: usize = 50_000;

#[derive(Debug)]
pub enum SearchServiceError {
    InvalidRequest(String),
    Forbidden(String),
    NotFound(String),
    Index(SearchIndexError),
    Session(SessionWorkspaceError),
}

impl fmt::Display for SearchServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(msg) => write!(f, "invalid search request: {msg}"),
            Self::Forbidden(msg) => write!(f, "forbidden: {msg}"),
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Index(err) => write!(f, "{err}"),
            Self::Session(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SearchServiceError {}

impl From<SearchIndexError> for SearchServiceError {
    fn from(value: SearchIndexError) -> Self {
        match value {
            SearchIndexError::InvalidQuery(m) | SearchIndexError::InvalidCursor(m) => Self::InvalidRequest(m),
            other => Self::Index(other),
        }
    }
}

impl From<SessionWorkspaceError> for SearchServiceError {
    fn from(value: SessionWorkspaceError) -> Self {
        match value {
            SessionWorkspaceError::Forbidden(m) => Self::Forbidden(m),
            SessionWorkspaceError::NotFound(m) => Self::NotFound(m),
            SessionWorkspaceError::InvalidInput(m) => Self::InvalidRequest(m),
            other => Self::Session(other),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalSearchRequest {
    pub query: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub branch_id: Option<String>,
    #[serde(default)]
    pub include_orphaned_branches: bool,
    #[serde(default)]
    pub before_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchRequest {
    pub query: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub before_entry_id: Option<String>,
    #[serde(default)]
    pub before_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchHit {
    pub entry_ref: String,
    pub entry_id: String,
    pub session_id: String,
    pub seq: u64,
    pub branch_id: String,
    pub role: String,
    pub snippet: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSearchResponse {
    pub session_id: String,
    pub hits: Vec<ContextSearchHit>,
    pub total_hits: u64,
    pub more: bool,
    pub incomplete: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextReadRequest {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub entry_ref: Option<String>,
    #[serde(default)]
    pub entries: Vec<String>,
    #[serde(default)]
    pub around: usize,
    #[serde(default)]
    pub from_seq: Option<u64>,
    #[serde(default)]
    pub to_seq: Option<u64>,
    #[serde(default)]
    pub before_seq: Option<u64>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub count: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotedMessage {
    pub entry_ref: String,
    pub entry_id: String,
    pub session_id: String,
    pub seq: u64,
    pub branch_id: String,
    pub role: String,
    pub content: String,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextReadResponse {
    pub session_id: String,
    pub messages: Vec<QuotedMessage>,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_from_seq: Option<u64>,
}

pub struct SearchJobsService {
    sessions: Arc<SessionWorkspaceManager>,
    index: Arc<SearchIndexStore>,
}

impl SearchJobsService {
    pub fn open(sessions: Arc<SessionWorkspaceManager>, server_dir: &Path) -> Result<Self, SearchServiceError> {
        let db_path = server_dir.join("search.sqlite");
        let index = Arc::new(SearchIndexStore::open(&db_path)?);
        let svc = Self { sessions, index };
        let _ = svc.sync_now()?;
        Ok(svc)
    }

    pub fn from_parts(sessions: Arc<SessionWorkspaceManager>, index: Arc<SearchIndexStore>) -> Self {
        Self { sessions, index }
    }

    pub fn sessions(&self) -> &Arc<SessionWorkspaceManager> {
        &self.sessions
    }

    pub fn index(&self) -> &Arc<SearchIndexStore> {
        &self.index
    }

    /// Reads committed transcripts read-only from `SessionStorage` without ever mutating source
    /// history (`InvNoSourceHistoryMutation`).
    pub fn snapshot_sources(&self) -> Result<Vec<ConversationSource>, SearchServiceError> {
        let storage = self.sessions.storage();
        let all_sessions = storage.list_sessions(true)?;
        let mut sources = Vec::with_capacity(all_sessions.len());

        for sess in all_sessions {
            let deleted = sess.status == SessionStatus::Removed;
            if deleted {
                sources.push(ConversationSource {
                    session_id: sess.id,
                    active_branch_id: sess.active_branch_id,
                    branches: Vec::new(),
                    entries: Vec::new(),
                    deleted: true,
                });
                continue;
            }
            let branches: Vec<BranchInfo> = storage
                .list_branches(&sess.id)?
                .into_iter()
                .map(|b| BranchInfo {
                    id: b.id,
                    parent_branch_id: b.parent_branch_id,
                    fork_seq: b.fork_seq,
                })
                .collect();
            let entries: Vec<IndexableEntry> = storage
                .list_all_history(&sess.id)?
                .into_iter()
                .map(|e| IndexableEntry {
                    session_id: e.session_id,
                    seq: e.seq,
                    entry_id: e.entry_id,
                    branch_id: e.branch_id,
                    role: e.role,
                    author_id: None,
                    content: e.content,
                    created_at_ms: e.created_at_ms,
                })
                .collect();
            sources.push(ConversationSource {
                session_id: sess.id,
                active_branch_id: sess.active_branch_id,
                branches,
                entries,
                deleted: false,
            });
        }
        Ok(sources)
    }

    pub fn sync_now(&self) -> Result<RepairReport, SearchServiceError> {
        let sources = self.snapshot_sources()?;
        Ok(self.index.sync_conversations(&sources, wall_now_ms())?)
    }

    pub fn rebuild_now(&self) -> Result<RepairReport, SearchServiceError> {
        let sources = self.snapshot_sources()?;
        Ok(self.index.rebuild_atomic(&sources, wall_now_ms())?)
    }

    fn authorized_session_ids(&self, auth: &AuthSession) -> Result<BTreeSet<String>, SearchServiceError> {
        let storage = self.sessions.storage();
        let things_admin = self.sessions.things_admin();
        let mut allowed = BTreeSet::new();
        for sess in storage.list_sessions(false)? {
            let decision =
                SessionAccessEvaluator::evaluate(storage, things_admin, &sess, auth, SessionAccessAction::View)?;
            if decision.allowed {
                allowed.insert(sess.id);
            }
        }
        Ok(allowed)
    }

    pub fn resolve_live_auth_for_person(&self, person_id: &str) -> Result<AuthSession, SearchServiceError> {
        let person = self
            .sessions
            .identity()
            .get_person(person_id)
            .map_err(|_| SearchServiceError::Forbidden(format!("unknown person `{person_id}`")))?;
        Ok(AuthSession {
            sign_in_id: "tool-live-check".to_owned(),
            person_id: person.person_id,
            person_name: person.name,
            role: person.role,
            expires_at_ms: u64::MAX,
        })
    }

    fn require_live_view(&self, session_id: &str, auth: &AuthSession) -> Result<(), SearchServiceError> {
        let decision = self
            .sessions
            .check_access(session_id, auth, SessionAccessAction::View)?;
        if decision.allowed {
            Ok(())
        } else {
            Err(SearchServiceError::Forbidden(decision.reason))
        }
    }

    pub fn status(&self, auth: &AuthSession) -> Result<SearchIndexStatus, SearchServiceError> {
        let allowed = self.authorized_session_ids(auth)?;
        Ok(self.index.status(Some(&allowed))?)
    }

    /// Global search strictly filtered by live `SessionAccess` at delivery (`InvAuthorizedHitsOnly`).
    pub fn global_search(
        &self,
        auth: &AuthSession,
        req: &GlobalSearchRequest,
    ) -> Result<SearchPage, SearchServiceError> {
        if self.index.needs_rebuild() {
            let _ = self.sync_now()?;
        }
        let allowed = self.authorized_session_ids(auth)?;
        let filter = if let Some(explicit_sid) = req.session_id.as_deref().filter(|s| !s.is_empty()) {
            if !allowed.contains(explicit_sid) {
                return Err(SearchServiceError::Forbidden(
                    "caller lacks live SessionAccess to requested session".to_owned(),
                ));
            }
            let mut single = BTreeSet::new();
            single.insert(explicit_sid.to_owned());
            single
        } else {
            allowed
        };

        let limit = req.limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT);

        let query = SearchQuery {
            query: req.query.clone(),
            session_filter: Some(filter),
            branch_id: req.branch_id.clone(),
            include_orphaned_branches: req.include_orphaned_branches,
            before_seq: req.before_seq,
            limit,
            cursor: req.cursor.clone(),
        };
        Ok(self.index.search(&query)?)
    }

    /// Agent-local earlier-message search, strictly scoped to `caller_session_id` and verified
    /// against live `SessionAccess`.
    pub fn context_search_history(
        &self,
        caller_session_id: &str,
        auth: &AuthSession,
        req: &ContextSearchRequest,
    ) -> Result<ContextSearchResponse, SearchServiceError> {
        if let Some(requested_sid) = req.session_id.as_deref().filter(|s| !s.is_empty())
            && requested_sid != caller_session_id
        {
            return Err(SearchServiceError::Forbidden(
                "context_search_history cannot cross session boundaries".to_owned(),
            ));
        }
        self.require_live_view(caller_session_id, auth)?;
        let incomplete = self.index.needs_rebuild();
        if incomplete {
            let _ = self.sync_now()?;
        }

        let before_seq = if let Some(entry_id) = req.before_entry_id.as_deref().filter(|s| !s.is_empty()) {
            let target = self
                .sessions
                .storage()
                .get_history_by_entry_id(caller_session_id, entry_id)?
                .ok_or_else(|| SearchServiceError::NotFound(format!("entry `{entry_id}` not found")))?;
            Some(target.seq)
        } else {
            req.before_seq
        };

        let limit = req
            .limit
            .unwrap_or(DEFAULT_CONTEXT_SEARCH_LIMIT)
            .clamp(1, MAX_CONTEXT_SEARCH_LIMIT);

        let mut single = BTreeSet::new();
        single.insert(caller_session_id.to_owned());
        let page = self.index.search(&SearchQuery {
            query: req.query.clone(),
            session_filter: Some(single),
            branch_id: None,
            include_orphaned_branches: false,
            before_seq,
            limit,
            cursor: None,
        })?;

        let hits = page
            .hits
            .into_iter()
            .map(|h| ContextSearchHit {
                entry_ref: h.entry_ref,
                entry_id: h.entry_id,
                session_id: h.session_id,
                seq: h.seq,
                branch_id: h.branch_id,
                role: h.role,
                snippet: h.snippet,
                created_at_ms: h.created_at_ms,
            })
            .collect();

        Ok(ContextSearchResponse {
            session_id: caller_session_id.to_owned(),
            hits,
            total_hits: page.total_hits,
            more: page.has_more,
            incomplete: page.stale,
        })
    }

    /// Agent-local stable-reference message read directly from committed `SessionStorage` so
    /// earlier messages remain readable after context compaction and never cross forbidden sessions.
    pub fn context_read_message(
        &self,
        caller_session_id: &str,
        auth: &AuthSession,
        req: &ContextReadRequest,
    ) -> Result<ContextReadResponse, SearchServiceError> {
        if let Some(requested_sid) = req.session_id.as_deref().filter(|s| !s.is_empty())
            && requested_sid != caller_session_id
        {
            return Err(SearchServiceError::Forbidden(
                "context_read_message cannot cross session boundaries".to_owned(),
            ));
        }
        self.require_live_view(caller_session_id, auth)?;

        let storage = self.sessions.storage();
        let sess = storage
            .get_session(caller_session_id)?
            .ok_or_else(|| SearchServiceError::NotFound(format!("session `{caller_session_id}` not found")))?;
        let branches: Vec<BranchInfo> = storage
            .list_branches(caller_session_id)?
            .into_iter()
            .map(|b| BranchInfo {
                id: b.id,
                parent_branch_id: b.parent_branch_id,
                fork_seq: b.fork_seq,
            })
            .collect();
        let lineage = compute_branch_lineage(&branches, &sess.active_branch_id);

        let all_entries: Vec<HistoryEntry> = storage
            .list_all_history(caller_session_id)?
            .into_iter()
            .filter(|e| {
                let stub = IndexableEntry {
                    session_id: e.session_id.clone(),
                    seq: e.seq,
                    entry_id: e.entry_id.clone(),
                    branch_id: e.branch_id.clone(),
                    role: e.role.clone(),
                    author_id: None,
                    content: String::new(),
                    created_at_ms: e.created_at_ms,
                };
                entry_on_lineage(&stub, &lineage)
            })
            .collect();

        let mode = req.mode.as_deref().unwrap_or("items");
        let (selected, next_from_seq) = match mode {
            "range" => select_range(&all_entries, req.from_seq, req.to_seq, req.limit),
            "tail" => select_tail(&all_entries, req.before_seq, req.count),
            "items" => select_items(caller_session_id, &all_entries, req)?,
            other => {
                return Err(SearchServiceError::InvalidRequest(format!(
                    "unsupported read mode `{other}`; expected items, range, or tail"
                )));
            }
        };

        let mut messages = Vec::new();
        let mut total_chars = 0usize;
        let mut truncated = false;
        for entry in selected {
            let entry_chars = entry.content.chars().count();
            if total_chars + entry_chars > MAX_CONTEXT_READ_CHARS && !messages.is_empty() {
                truncated = true;
                break;
            }
            total_chars += entry_chars;
            messages.push(QuotedMessage {
                entry_ref: format_entry_ref(&entry.session_id, &entry.entry_id),
                entry_id: entry.entry_id,
                session_id: entry.session_id,
                seq: entry.seq,
                branch_id: entry.branch_id,
                role: entry.role,
                content: entry.content,
                created_at_ms: entry.created_at_ms,
            });
        }

        Ok(ContextReadResponse {
            session_id: caller_session_id.to_owned(),
            messages,
            truncated,
            next_from_seq,
        })
    }

    pub fn is_owner_or_admin(&self, auth: &AuthSession) -> bool {
        auth.role == PersonRole::Owner
    }
}

fn parse_scoped_entry_id(caller_session_id: &str, raw_ref: &str) -> Result<String, SearchServiceError> {
    if let Some((sid, eid)) = raw_ref.split_once(':') {
        if sid != caller_session_id {
            return Err(SearchServiceError::Forbidden(
                "entry reference belongs to another session".to_owned(),
            ));
        }
        if eid.is_empty() {
            return Err(SearchServiceError::InvalidRequest("empty entry_id in ref".to_owned()));
        }
        Ok(eid.to_owned())
    } else if raw_ref.is_empty() {
        Err(SearchServiceError::InvalidRequest("empty entry reference".to_owned()))
    } else {
        Ok(raw_ref.to_owned())
    }
}

fn select_items(
    caller_session_id: &str,
    all_entries: &[HistoryEntry],
    req: &ContextReadRequest,
) -> Result<(Vec<HistoryEntry>, Option<u64>), SearchServiceError> {
    let mut raw_refs = req.entries.clone();
    if let Some(single) = req.entry_ref.as_deref().filter(|s| !s.is_empty()) {
        raw_refs.push(single.to_owned());
    }
    if raw_refs.is_empty() {
        return Err(SearchServiceError::InvalidRequest(
            "mode `items` requires `entryRef` or non-empty `entries`".to_owned(),
        ));
    }
    if raw_refs.len() > MAX_CONTEXT_READ_ITEMS {
        raw_refs.truncate(MAX_CONTEXT_READ_ITEMS);
    }
    let around = req.around.min(MAX_CONTEXT_AROUND);
    let mut wanted_indices: BTreeSet<usize> = BTreeSet::new();
    for r in &raw_refs {
        let eid = parse_scoped_entry_id(caller_session_id, r)?;
        if let Some(pos) = all_entries.iter().position(|e| e.entry_id == eid) {
            let start = pos.saturating_sub(around);
            let end = (pos + around + 1).min(all_entries.len());
            for idx in start..end {
                wanted_indices.insert(idx);
            }
        }
    }
    let selected = wanted_indices.into_iter().map(|i| all_entries[i].clone()).collect();
    Ok((selected, None))
}

fn select_range(
    all_entries: &[HistoryEntry],
    from_seq: Option<u64>,
    to_seq: Option<u64>,
    limit: Option<usize>,
) -> (Vec<HistoryEntry>, Option<u64>) {
    let start = from_seq.unwrap_or(0);
    let end = to_seq.unwrap_or(u64::MAX);
    let cap = limit.unwrap_or(20).clamp(1, MAX_CONTEXT_RANGE_LIMIT);
    let mut matched: Vec<HistoryEntry> = all_entries
        .iter()
        .filter(|e| e.seq >= start && e.seq <= end)
        .cloned()
        .collect();
    let next_from = if matched.len() > cap {
        let next_seq = matched[cap].seq;
        matched.truncate(cap);
        Some(next_seq)
    } else {
        None
    };
    (matched, next_from)
}

fn select_tail(
    all_entries: &[HistoryEntry],
    before_seq: Option<u64>,
    count: Option<usize>,
) -> (Vec<HistoryEntry>, Option<u64>) {
    let cap = count.unwrap_or(10).clamp(1, MAX_CONTEXT_TAIL_COUNT);
    let filtered: Vec<&HistoryEntry> = all_entries
        .iter()
        .filter(|e| before_seq.is_none_or(|b| e.seq < b))
        .collect();
    let start = filtered.len().saturating_sub(cap);
    let selected = filtered[start..].iter().map(|e| (*e).clone()).collect();
    (selected, None)
}
