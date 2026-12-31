use super::anchors::{CreateCommentInput, HandoffInput, ReviewCommentStore};
use super::backend::{GitVcsBackend, VcsBackend};
use super::types::{
    AnchorSide, DEFAULT_MAX_PATCH_BYTES, DEFAULT_MAX_PATCH_LINES, GitReviewError, RepoTarget, RevisionQuery,
};
use crate::http::{AdmittedHttpRequest, HttpRouter, RoamHttpResponse, RouteHandler};
use crate::identity::http::authenticate_http_request;
use crate::identity::{AuthSession, IdentityStore, PersonRole, wall_now_ms};
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const VCS_HEALTH_PATH: &str = "/_ultron-roam/vcs/health";
pub const VCS_STACK_PATH: &str = "/_ultron-roam/vcs/stack";
pub const VCS_DIFF_PATH: &str = "/_ultron-roam/vcs/diff";
pub const VCS_COMMENTS_PATH: &str = "/_ultron-roam/vcs/comments";
pub const VCS_HANDOFF_PATH: &str = "/_ultron-roam/vcs/comments/handoff";
pub const VCS_DELIVERIES_PATH: &str = "/_ultron-roam/vcs/deliveries";
pub const VCS_GRANTS_PATH: &str = "/_ultron-roam/vcs/grants";

#[derive(Clone)]
pub struct GitReviewService {
    backend: Arc<dyn VcsBackend>,
    store: Arc<ReviewCommentStore>,
    default_repo: PathBuf,
}

impl GitReviewService {
    pub fn new(backend: Arc<dyn VcsBackend>, default_repo: PathBuf) -> Self {
        Self {
            backend,
            store: Arc::new(ReviewCommentStore::new()),
            default_repo,
        }
    }

    pub fn from_server_dirs(data_dir: &Path) -> Self {
        let repo = std::env::var_os("ROAM_GIT_REPO")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| {
                data_dir
                    .parent()
                    .map_or_else(|| data_dir.to_path_buf(), Path::to_path_buf)
            });
        Self::new(Arc::new(GitVcsBackend), repo)
    }

    pub fn backend(&self) -> &Arc<dyn VcsBackend> {
        &self.backend
    }

    pub fn store(&self) -> &Arc<ReviewCommentStore> {
        &self.store
    }

    pub fn default_repo(&self) -> &Path {
        &self.default_repo
    }

    pub fn check_read_permission(&self, session: &AuthSession) -> Result<(), GitReviewError> {
        let default_allowed = matches!(session.role, PersonRole::Owner | PersonRole::Member);
        if self.store.has_read_grant(&session.person_id, default_allowed)? {
            Ok(())
        } else {
            Err(GitReviewError::Forbidden(format!(
                "read permission denied for {}",
                session.person_id
            )))
        }
    }

    fn resolve_repo_path(&self, raw: Option<&str>) -> PathBuf {
        raw.filter(|s| !s.trim().is_empty())
            .map_or_else(|| self.default_repo.clone(), PathBuf::from)
    }

    fn resolve_target(&self, params: &BTreeMap<String, String>) -> RepoTarget {
        RepoTarget {
            local_path: self.resolve_repo_path(params.get("repo").map(String::as_str)),
            remote_path: params.get("remote").filter(|s| !s.trim().is_empty()).cloned(),
            base_ref: params.get("base").filter(|s| !s.trim().is_empty()).cloned(),
        }
    }
}

type EndpointFn = fn(&GitReviewService, &AuthSession, &AdmittedHttpRequest) -> Result<RoamHttpResponse, GitReviewError>;

const VCS_ROUTE_TABLE: &[(&str, &str, EndpointFn)] = &[
    ("GET", VCS_HEALTH_PATH, handle_health),
    ("GET", VCS_STACK_PATH, handle_stack),
    ("GET", VCS_DIFF_PATH, handle_diff),
    ("GET", VCS_COMMENTS_PATH, handle_list_comments),
    ("POST", VCS_COMMENTS_PATH, handle_create_comment),
    ("POST", VCS_HANDOFF_PATH, handle_handoff),
    ("GET", VCS_DELIVERIES_PATH, handle_list_deliveries),
    ("POST", VCS_GRANTS_PATH, handle_set_grant),
];

pub fn register_git_review_routes(router: &HttpRouter, identity: Arc<IdentityStore>, service: Arc<GitReviewService>) {
    let mut routes: BTreeMap<String, RouteHandler> = BTreeMap::new();
    for &(method, path, handler_fn) in VCS_ROUTE_TABLE {
        let id = Arc::clone(&identity);
        let svc = Arc::clone(&service);
        routes.insert(
            format!("{method} {path}"),
            Arc::new(move |req| {
                let session = match authenticate_http_request(&id, req, wall_now_ms()) {
                    Ok(s) => s,
                    Err(err) => return err_json(&GitReviewError::Unauthorized(err.to_string())),
                };
                match handler_fn(&svc, &session, req) {
                    Ok(resp) => resp,
                    Err(err) => err_json(&err),
                }
            }),
        );
    }
    drop(router.register_base_routes("pi.vcs", routes));
}

fn handle_health(
    service: &GitReviewService,
    session: &AuthSession,
    _req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    Ok(ok_json(&json!({
        "backend": service.backend.kind(),
        "defaultRepo": service.default_repo.display().to_string(),
        "personId": session.person_id,
    })))
}

fn handle_stack(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let params = parse_query_params(req.query.as_deref());
    let target = service.resolve_target(&params);
    let stack = service.backend.resolve_stack(&target)?;
    Ok(ok_json(&stack))
}

fn handle_diff(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let params = parse_query_params(req.query.as_deref());
    let target = service.resolve_target(&params);
    let revision = params.get("rev").cloned().unwrap_or_else(|| "working".to_owned());
    let max_bytes = params
        .get("maxBytes")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_PATCH_BYTES);
    let max_lines = params
        .get("maxLines")
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_MAX_PATCH_LINES);
    let query = RevisionQuery {
        revision,
        file_path: params.get("path").filter(|s| !s.trim().is_empty()).cloned(),
        max_bytes,
        max_lines,
    };
    let files = service.backend.read_diff(&target, &query)?;
    Ok(ok_json(&json!({
        "revision": query.revision,
        "files": files,
    })))
}

fn handle_list_comments(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let params = parse_query_params(req.query.as_deref());
    let target = service.resolve_target(&params);
    let rev = params.get("rev").cloned().unwrap_or_else(|| "working".to_owned());
    let repo_id = canonical_repo_id(&target.local_path);
    let comments = service.store.list_comments_remapped(&repo_id, |file_path| {
        service.backend.read_file_lines(&target, file_path, &rev).ok().flatten()
    })?;
    Ok(ok_json(&json!({ "repoId": repo_id, "comments": comments })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateCommentBody {
    repo: Option<String>,
    file_path: String,
    line: u32,
    #[serde(default = "default_anchor_side")]
    side: AnchorSide,
    line_content: Option<String>,
    #[serde(default = "default_working_rev")]
    revision_id: String,
    body: String,
}

fn default_anchor_side() -> AnchorSide {
    AnchorSide::New
}

fn default_working_rev() -> String {
    "working".to_owned()
}

fn handle_create_comment(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let body: CreateCommentBody = serde_json::from_slice(&req.body)
        .map_err(|err| GitReviewError::InvalidRequest(format!("invalid comment payload: {err}")))?;
    let local_path = service.resolve_repo_path(body.repo.as_deref());
    let target = RepoTarget {
        local_path: local_path.clone(),
        remote_path: None,
        base_ref: None,
    };
    let line_content = match body.line_content {
        Some(content) => content,
        None => {
            let lines = service
                .backend
                .read_file_lines(&target, &body.file_path, &body.revision_id)?
                .unwrap_or_default();
            let idx = usize::try_from(body.line.saturating_sub(1)).unwrap_or(usize::MAX);
            lines.get(idx).cloned().unwrap_or_default()
        }
    };
    let comment = service.store.create_comment(CreateCommentInput {
        repo_id: canonical_repo_id(&local_path),
        author_id: session.person_id.clone(),
        file_path: body.file_path,
        line: body.line,
        side: body.side,
        line_content,
        revision_id: body.revision_id,
        body: body.body,
        now_ms: wall_now_ms(),
    })?;
    Ok(status_json(201, &comment))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandoffBody {
    repo: Option<String>,
    conversation_id: String,
    comment_ids: Vec<String>,
    idempotency_key: Option<String>,
}

fn handle_handoff(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let body: HandoffBody = serde_json::from_slice(&req.body)
        .map_err(|err| GitReviewError::InvalidRequest(format!("invalid handoff payload: {err}")))?;
    let local_path = service.resolve_repo_path(body.repo.as_deref());
    let delivery = service.store.handoff_to_conversation(HandoffInput {
        repo_id: canonical_repo_id(&local_path),
        conversation_id: body.conversation_id,
        comment_ids: body.comment_ids,
        idempotency_key: body.idempotency_key,
        now_ms: wall_now_ms(),
    })?;
    Ok(ok_json(&delivery))
}

fn handle_list_deliveries(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    service.check_read_permission(session)?;
    let params = parse_query_params(req.query.as_deref());
    let conversation_id = params
        .get("conversationId")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| GitReviewError::InvalidRequest("conversationId query parameter required".to_owned()))?;
    let deliveries = service.store.list_deliveries(conversation_id)?;
    Ok(ok_json(&json!({
        "conversationId": conversation_id,
        "deliveries": deliveries,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrantBody {
    person_id: String,
    allow_read: bool,
}

fn handle_set_grant(
    service: &GitReviewService,
    session: &AuthSession,
    req: &AdmittedHttpRequest,
) -> Result<RoamHttpResponse, GitReviewError> {
    if session.role != PersonRole::Owner {
        return Err(GitReviewError::Forbidden(
            "only an owner may update read grants".to_owned(),
        ));
    }
    let body: GrantBody = serde_json::from_slice(&req.body)
        .map_err(|err| GitReviewError::InvalidRequest(format!("invalid grant payload: {err}")))?;
    service.store.set_read_grant(&body.person_id, body.allow_read)?;
    Ok(ok_json(&json!({
        "personId": body.person_id,
        "allowRead": body.allow_read,
    })))
}

fn canonical_repo_id(path: &Path) -> String {
    std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn parse_query_params(query: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(raw) = query else {
        return map;
    };
    for pair in raw.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let mut out = Vec::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn ok_json<T: serde::Serialize>(value: &T) -> RoamHttpResponse {
    status_json(200, value)
}

fn status_json<T: serde::Serialize>(status: u16, value: &T) -> RoamHttpResponse {
    let body = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        _ => "Internal Server Error",
    };
    RoamHttpResponse {
        status,
        reason,
        headers: vec![("content-type".to_owned(), "application/json; charset=utf-8".to_owned())],
        body,
    }
}

fn err_json(err: &GitReviewError) -> RoamHttpResponse {
    status_json(
        err.status_code(),
        &json!({
            "error": err.code_str(),
            "message": err.to_string(),
        }),
    )
}
