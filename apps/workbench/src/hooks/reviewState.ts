import { normalizeReviewSession } from "../reviewDisplay.ts";
import type {
  ReviewFileDiff,
  ReviewProgressState,
  ReviewQuestionAnswer,
  ReviewScopeRequest,
  ReviewSession,
  ReviewStory,
  ReviewStoryDetail,
  ReviewSymbolChange,
} from "../reviewTypes";

export interface ReviewState {
  generation: number;
  scope: ReviewScopeRequest | undefined;
  session: ReviewSession | null;
  loading: boolean;
  error: string | null;
  activeStoryId: string | null;
  details: Record<string, ReviewStoryDetail>;
  detailLoading: boolean;
  selectedFilePath: string | null;
  fileDiffs: Record<string, ReviewFileDiff>;
  fileDiffLoading: boolean;
  highlightedHunkIdx: number | null;
  activeSymbolId: string | null;
  progress: ReviewProgressState | null;
  answer: ReviewQuestionAnswer | null;
  asking: boolean;
}

export type ReviewAction =
  | { type: "load_started"; generation: number; scope: ReviewScopeRequest | undefined }
  | { type: "session_loaded"; generation: number; session: ReviewSession }
  | { type: "failed"; generation: number; message: string }
  | { type: "detail_requested" }
  | { type: "detail_loaded"; generation: number; storyId: string; detail: ReviewStoryDetail }
  | { type: "file_diff_requested" }
  | { type: "file_diff_loaded"; generation: number; diff: ReviewFileDiff }
  | { type: "story_selected"; storyId: string; relPath?: string }
  | { type: "file_selected"; relPath: string }
  | { type: "symbol_selected"; symbol: ReviewSymbolChange }
  | { type: "progress_saved"; progress: ReviewProgressState }
  | { type: "ask_started" }
  | { type: "answered"; generation: number; storyId: string | null; answer: ReviewQuestionAnswer };

export function initialReviewState(): ReviewState {
  return {
    generation: 0,
    scope: undefined,
    session: null,
    loading: false,
    error: null,
    activeStoryId: null,
    details: {},
    detailLoading: false,
    selectedFilePath: null,
    fileDiffs: {},
    fileDiffLoading: false,
    highlightedHunkIdx: null,
    activeSymbolId: null,
    progress: null,
    answer: null,
    asking: false,
  };
}

function firstFilePath(story: ReviewStory | undefined): string | null {
  return story?.files[0]?.path ?? null;
}

function findStory(state: ReviewState, storyId: string | null): ReviewStory | undefined {
  return state.session?.stories.find((s) => s.id === storyId);
}

function loadSession(state: ReviewState, raw: ReviewSession): ReviewState {
  const session = normalizeReviewSession(raw);
  const story = findStory({ ...state, session }, session.active_story_id) ?? session.stories[0];
  const seeded = story && session.initial_detail ? { [story.id]: session.initial_detail } : {};
  return {
    ...state,
    session,
    loading: false,
    progress: session.progress,
    activeStoryId: story?.id ?? null,
    details: seeded,
    fileDiffs: {},
    selectedFilePath: firstFilePath(story),
    highlightedHunkIdx: null,
    activeSymbolId: null,
    answer: null,
  };
}

function selectStory(state: ReviewState, storyId: string, relPath: string | undefined): ReviewState {
  const story = findStory(state, storyId);
  if (!story) {
    return state;
  }
  return {
    ...state,
    error: null,
    activeStoryId: storyId,
    selectedFilePath: relPath ?? firstFilePath(story),
    highlightedHunkIdx: null,
    activeSymbolId: null,
    answer: null,
    asking: false,
  };
}

function isCurrent(state: ReviewState, generation: number): boolean {
  return state.generation === generation;
}

export function reviewReducer(state: ReviewState, action: ReviewAction): ReviewState {
  switch (action.type) {
    case "load_started":
      return { ...state, generation: action.generation, scope: action.scope, loading: true, error: null };
    case "session_loaded":
      return isCurrent(state, action.generation) ? loadSession(state, action.session) : state;
    case "failed":
      return isCurrent(state, action.generation)
        ? { ...state, loading: false, detailLoading: false, fileDiffLoading: false, asking: false, error: action.message }
        : state;
    case "detail_requested":
      return { ...state, detailLoading: true };
    case "detail_loaded":
      return isCurrent(state, action.generation)
        ? { ...state, detailLoading: false, details: { ...state.details, [action.storyId]: action.detail } }
        : state;
    case "file_diff_requested":
      return { ...state, fileDiffLoading: true };
    case "file_diff_loaded":
      return isCurrent(state, action.generation)
        ? { ...state, fileDiffLoading: false, fileDiffs: { ...state.fileDiffs, [action.diff.path]: action.diff } }
        : state;
    case "story_selected":
      return selectStory(state, action.storyId, action.relPath);
    case "file_selected":
      return { ...state, error: null, selectedFilePath: action.relPath, highlightedHunkIdx: null, activeSymbolId: null };
    case "symbol_selected":
      return {
        ...state,
        selectedFilePath: action.symbol.file,
        activeSymbolId: action.symbol.id,
        highlightedHunkIdx: action.symbol.hunk_indices[0] ?? null,
      };
    case "progress_saved":
      return state.progress?.progress_key === action.progress.progress_key ? { ...state, progress: action.progress } : state;
    case "ask_started":
      return { ...state, asking: true };
    case "answered":
      return isCurrent(state, action.generation) && state.activeStoryId === action.storyId
        ? { ...state, asking: false, answer: action.answer }
        : state;
  }
}

export function selectActiveStory(state: ReviewState): ReviewStory | null {
  return findStory(state, state.activeStoryId) ?? null;
}

export function selectActiveDetail(state: ReviewState): ReviewStoryDetail | null {
  return state.activeStoryId ? (state.details[state.activeStoryId] ?? null) : null;
}

export function selectActiveFileDiff(state: ReviewState): ReviewFileDiff | null {
  const path = state.selectedFilePath;
  if (!path) {
    return null;
  }
  const inDetail = selectActiveDetail(state)?.file_diffs.find((d) => d.path === path);
  return inDetail ?? state.fileDiffs[path] ?? null;
}

export function adjacentStoryId(state: ReviewState, delta: 1 | -1): string | null {
  const stories = state.session?.stories ?? [];
  const idx = stories.findIndex((s) => s.id === state.activeStoryId);
  return stories[idx + delta]?.id ?? null;
}

export function ownerStoryOfFile(state: ReviewState, relPath: string): ReviewStory | undefined {
  const active = selectActiveStory(state);
  if (active?.files.some((f) => f.path === relPath)) {
    return active;
  }
  return state.session?.stories.find((s) => s.files.some((f) => f.path === relPath));
}

export function needsFileDiff(state: ReviewState): boolean {
  const detail = selectActiveDetail(state);
  const path = state.selectedFilePath;
  return Boolean(detail && path && !selectActiveFileDiff(state));
}
