import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntime } from "./tauri";
import type {
  ReviewFileDiff,
  ReviewProgressState,
  ReviewQuestionAnswer,
  ReviewScopeRequest,
  ReviewSession,
  ReviewStoryDetail,
  SaveReviewProgressInput,
} from "../reviewTypes";

async function callReviewRpc<T>(method: string, params: Record<string, unknown>): Promise<T> {
  const res = await fetch("/api/rpc", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ method, params }),
  });
  const contentType = res.headers.get("content-type") ?? "";
  if (!contentType.toLowerCase().includes("application/json")) {
    throw new Error(`Review backend unavailable (HTTP ${res.status})`);
  }
  const body: unknown = await res.json();
  if (res.ok) {
    return body as T;
  }
  if (typeof body === "object" && body !== null && "error" in body && typeof (body as { error: unknown }).error === "string") {
    throw new Error((body as { error: string }).error);
  }
  throw new Error(`Review RPC ${method} failed (${res.status})`);
}

function buildUnavailableSession(reason: string): ReviewSession {
  return {
    repo_name: "unavailable",
    availability: "unavailable",
    unavailable_reason: reason,
    hint: "Run Ultron Workbench desktop or `ultron workbench serve` against a Git repository.",
    scope: {
      kind: "branch",
      label: "Unavailable",
      base_ref: "",
      head_ref: "",
      resolved_base_sha: null,
      resolved_head_sha: null,
      short_base_sha: null,
      short_head_sha: null,
      default_base_ref: null,
      current_branch: null,
      untracked_file_count: 0,
      staged_file_count: 0,
      unstaged_file_count: 0,
    },
    available_scopes: [],
    available_refs: [],
    commits: [],
    total_commit_count: 0,
    changed_file_count: 0,
    total_additions: 0,
    total_deletions: 0,
    stories: [],
    active_story_id: null,
    initial_detail: null,
    progress: {
      progress_key: "",
      scope_key: "",
      reviewed_story_ids: [],
      reviewed_file_paths: [],
      notes: {},
    },
    since_last_review: null,
  };
}

function toTauriScope(scope?: ReviewScopeRequest) {
  if (!scope) {
    return null;
  }
  return {
    scopeKind: scope.scopeKind ?? null,
    baseRev: scope.baseRev ?? null,
    headRev: scope.headRev ?? null,
  };
}

function toRpcScopeParams(repoPath: string | undefined, scope?: ReviewScopeRequest): Record<string, unknown> {
  return {
    repoPath: repoPath ?? null,
    scopeKind: scope?.scopeKind ?? null,
    baseRev: scope?.baseRev ?? null,
    headRev: scope?.headRev ?? null,
  };
}

export async function loadReviewSession(
  repoPath: string | undefined,
  scope?: ReviewScopeRequest,
): Promise<ReviewSession> {
  if (!isTauriRuntime()) {
    try {
      return await callReviewRpc<ReviewSession>("load_review_session", toRpcScopeParams(repoPath, scope));
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      return buildUnavailableSession(msg);
    }
  }
  return invoke<ReviewSession>("load_review_session", {
    repoPath: repoPath ?? null,
    scope: toTauriScope(scope),
  });
}

export async function loadReviewStoryDetail(
  repoPath: string | undefined,
  storyId: string,
  scope?: ReviewScopeRequest,
): Promise<ReviewStoryDetail> {
  if (!isTauriRuntime()) {
    return callReviewRpc<ReviewStoryDetail>("load_review_story_detail", {
      ...toRpcScopeParams(repoPath, scope),
      storyId,
    });
  }
  return invoke<ReviewStoryDetail>("load_review_story_detail", {
    repoPath: repoPath ?? null,
    scope: toTauriScope(scope),
    storyId,
  });
}

export async function loadReviewFileDiff(
  repoPath: string | undefined,
  relPath: string,
  scope?: ReviewScopeRequest,
): Promise<ReviewFileDiff> {
  if (!isTauriRuntime()) {
    return callReviewRpc<ReviewFileDiff>("load_review_file_diff", {
      ...toRpcScopeParams(repoPath, scope),
      relPath,
    });
  }
  return invoke<ReviewFileDiff>("load_review_file_diff", {
    repoPath: repoPath ?? null,
    scope: toTauriScope(scope),
    relPath,
  });
}

export async function saveReviewProgress(
  repoPath: string | undefined,
  input: SaveReviewProgressInput,
): Promise<ReviewProgressState> {
  const payload = { ...input, note: input.note ?? null };
  if (!isTauriRuntime()) {
    return callReviewRpc<ReviewProgressState>("save_review_progress", {
      repoPath: repoPath ?? null,
      ...payload,
    });
  }
  return invoke<ReviewProgressState>("save_review_progress", {
    repoPath: repoPath ?? null,
    payload,
  });
}

export async function askReviewQuestion(
  repoPath: string | undefined,
  question: string,
  opts: {
    scope?: ReviewScopeRequest;
    storyId?: string | null;
    filePath?: string | null;
  },
): Promise<ReviewQuestionAnswer> {
  if (!isTauriRuntime()) {
    return callReviewRpc<ReviewQuestionAnswer>("ask_review_question", {
      ...toRpcScopeParams(repoPath, opts.scope),
      storyId: opts.storyId ?? null,
      filePath: opts.filePath ?? null,
      question,
    });
  }
  return invoke<ReviewQuestionAnswer>("ask_review_question", {
    repoPath: repoPath ?? null,
    payload: {
      scopeKind: opts.scope?.scopeKind ?? null,
      baseRev: opts.scope?.baseRev ?? null,
      headRev: opts.scope?.headRev ?? null,
      storyId: opts.storyId ?? null,
      filePath: opts.filePath ?? null,
      question,
    },
  });
}
