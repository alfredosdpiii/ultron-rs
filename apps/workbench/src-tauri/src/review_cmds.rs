use std::path::PathBuf;

use crate::{AppState, resolve_repo, run_blocking};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TauriScopePayload {
    pub scope_kind: Option<String>,
    pub base_rev: Option<String>,
    pub head_rev: Option<String>,
}

impl TauriScopePayload {
    fn into_request(self) -> Result<workbench::review::ReviewScopeRequest, String> {
        let kind = match self.scope_kind {
            Some(raw) => Some(
                workbench::review::ReviewScopeKind::from_str_opt(&raw)
                    .ok_or_else(|| format!("unknown scope_kind `{raw}`"))?,
            ),
            None => None,
        };
        Ok(workbench::review::ReviewScopeRequest {
            kind,
            base_rev: self.base_rev,
            head_rev: self.head_rev,
        })
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TauriSaveProgressPayload {
    pub progress_key: String,
    pub scope_key: String,
    pub base_sha: String,
    pub head_sha: String,
    pub item_kind: String,
    pub item_id: String,
    pub reviewed: bool,
    pub note: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TauriAskQuestionPayload {
    pub scope_kind: Option<String>,
    pub base_rev: Option<String>,
    pub head_rev: Option<String>,
    pub story_id: Option<String>,
    pub file_path: Option<String>,
    pub question: String,
}

fn scope_or_default(scope: Option<TauriScopePayload>) -> Result<workbench::review::ReviewScopeRequest, String> {
    match scope {
        Some(payload) => payload.into_request(),
        None => Ok(workbench::review::ReviewScopeRequest::default()),
    }
}

fn repo_and_agent(repo_path: Option<String>, state: &tauri::State<'_, AppState>) -> (PathBuf, PathBuf) {
    (resolve_repo(repo_path, &state.default_repo), state.agent_dir.clone())
}

#[tauri::command]
pub async fn load_review_session(
    repo_path: Option<String>,
    scope: Option<TauriScopePayload>,
    state: tauri::State<'_, AppState>,
) -> Result<workbench::review::ReviewSession, String> {
    let (repo, agent_dir) = repo_and_agent(repo_path, &state);
    let req = scope_or_default(scope)?;
    run_blocking(move || workbench::load_review_session(&repo, &agent_dir, req).map_err(|err| err.to_string())).await
}

#[tauri::command]
pub async fn load_review_story_detail(
    repo_path: Option<String>,
    scope: Option<TauriScopePayload>,
    story_id: String,
    state: tauri::State<'_, AppState>,
) -> Result<workbench::review::ReviewStoryDetail, String> {
    let (repo, agent_dir) = repo_and_agent(repo_path, &state);
    let req = scope_or_default(scope)?;
    run_blocking(move || {
        workbench::load_review_story_detail(&repo, &agent_dir, req, &story_id).map_err(|err| err.to_string())
    })
    .await
}

#[tauri::command]
pub async fn load_review_file_diff(
    repo_path: Option<String>,
    scope: Option<TauriScopePayload>,
    rel_path: String,
    state: tauri::State<'_, AppState>,
) -> Result<workbench::review::ReviewFileDiff, String> {
    let (repo, agent_dir) = repo_and_agent(repo_path, &state);
    let req = scope_or_default(scope)?;
    run_blocking(move || {
        workbench::load_review_file_diff(&repo, &agent_dir, req, &rel_path).map_err(|err| err.to_string())
    })
    .await
}

#[tauri::command]
pub async fn save_review_progress(
    repo_path: Option<String>,
    payload: TauriSaveProgressPayload,
    state: tauri::State<'_, AppState>,
) -> Result<workbench::review::ReviewProgressState, String> {
    let (repo, agent_dir) = repo_and_agent(repo_path, &state);
    let item_kind = workbench::review::ReviewProgressItemKind::from_str_opt(&payload.item_kind)
        .ok_or_else(|| format!("unknown item_kind `{}`", payload.item_kind))?;
    let req = workbench::review::SaveReviewProgressRequest {
        progress_key: payload.progress_key,
        scope_key: payload.scope_key,
        base_sha: payload.base_sha,
        head_sha: payload.head_sha,
        item_kind,
        item_id: payload.item_id,
        reviewed: payload.reviewed,
        note: payload.note,
    };
    run_blocking(move || workbench::save_review_progress(&repo, &agent_dir, req).map_err(|err| err.to_string())).await
}

#[tauri::command]
pub async fn ask_review_question(
    repo_path: Option<String>,
    payload: TauriAskQuestionPayload,
    state: tauri::State<'_, AppState>,
) -> Result<workbench::review::ReviewQuestionAnswer, String> {
    let (repo, agent_dir) = repo_and_agent(repo_path, &state);
    let req = TauriScopePayload {
        scope_kind: payload.scope_kind,
        base_rev: payload.base_rev,
        head_rev: payload.head_rev,
    }
    .into_request()?;
    run_blocking(move || {
        workbench::ask_review_question(
            &repo,
            &agent_dir,
            req,
            payload.story_id.as_deref(),
            payload.file_path.as_deref(),
            &payload.question,
        )
        .map_err(|err| err.to_string())
    })
    .await
}
