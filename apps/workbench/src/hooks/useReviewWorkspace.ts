import { useCallback, useEffect, useMemo, useReducer, useRef } from "react";
import {
  askReviewQuestion,
  loadReviewFileDiff,
  loadReviewSession,
  loadReviewStoryDetail,
  saveReviewProgress,
} from "../api/reviewApi";
import type { ReviewProgressItemKind, ReviewScopeRequest, ReviewSymbolChange } from "../reviewTypes";
import {
  adjacentStoryId,
  initialReviewState,
  needsFileDiff,
  ownerStoryOfFile,
  reviewReducer,
  selectActiveDetail,
  selectActiveFileDiff,
  selectActiveStory,
  type ReviewAction,
  type ReviewState,
} from "./reviewState";

interface RequestContext {
  generation: number;
  scope: ReviewScopeRequest | undefined;
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export function useReviewWorkspace(repoPath: string | undefined) {
  const [state, dispatch] = useReducer(reviewReducer, undefined, initialReviewState);
  const latest = useRef<ReviewState>(state);
  latest.current = state;
  const generationCounter = useRef(0);

  const run = useCallback((ctx: RequestContext, work: (ctx: RequestContext) => Promise<ReviewAction>) => {
    work(ctx)
      .then(dispatch)
      .catch((err: unknown) => dispatch({ type: "failed", generation: ctx.generation, message: errorMessage(err) }));
  }, []);

  const send = useCallback(
    (begin: ReviewAction, work: (ctx: RequestContext) => Promise<ReviewAction>) => {
      dispatch(begin);
      run({ generation: generationCounter.current, scope: latest.current.scope }, work);
    },
    [run],
  );

  const load = useCallback(
    (nextScope: ReviewScopeRequest | undefined) => {
      generationCounter.current += 1;
      const generation = generationCounter.current;
      dispatch({ type: "load_started", generation, scope: nextScope });
      run({ generation, scope: nextScope }, async () => ({
        type: "session_loaded",
        generation,
        session: await loadReviewSession(repoPath, nextScope),
      }));
    },
    [repoPath, run],
  );

  const fetchDetail = useCallback(
    (storyId: string) =>
      send({ type: "detail_requested" }, async ({ generation, scope }) => ({
        type: "detail_loaded",
        generation,
        storyId,
        detail: await loadReviewStoryDetail(repoPath, storyId, scope),
      })),
    [repoPath, send],
  );

  const fetchFileDiff = useCallback(
    (relPath: string) =>
      send({ type: "file_diff_requested" }, async ({ generation, scope }) => ({
        type: "file_diff_loaded",
        generation,
        diff: await loadReviewFileDiff(repoPath, relPath, scope),
      })),
    [repoPath, send],
  );

  useEffect(() => {
    if (repoPath) {
      load(undefined);
    }
  }, [repoPath, load]);

  const activeStoryId = state.activeStoryId;
  const awaitingDetail = Boolean(activeStoryId && !state.details[activeStoryId] && !state.loading && !state.detailLoading && !state.error);

  useEffect(() => {
    if (awaitingDetail && activeStoryId) {
      fetchDetail(activeStoryId);
    }
  }, [awaitingDetail, activeStoryId, fetchDetail]);

  const awaitingFileDiff = needsFileDiff(state) && !state.fileDiffLoading && !state.error;

  useEffect(() => {
    if (awaitingFileDiff && state.selectedFilePath) {
      fetchFileDiff(state.selectedFilePath);
    }
  }, [awaitingFileDiff, state.selectedFilePath, fetchFileDiff]);

  const persistProgress = useCallback(
    (itemKind: ReviewProgressItemKind, itemId: string, reviewed: boolean) => {
      const { session, progress } = latest.current;
      if (!session || !progress) {
        return;
      }
      run({ generation: generationCounter.current, scope: latest.current.scope }, async () => ({
        type: "progress_saved",
        progress: await saveReviewProgress(repoPath, {
          progressKey: progress.progress_key,
          scopeKey: progress.scope_key,
          baseSha: session.scope.resolved_base_sha ?? "",
          headSha: session.scope.resolved_head_sha ?? "",
          itemKind,
          itemId,
          reviewed,
        }),
      }));
    },
    [repoPath, run],
  );

  const ask = useCallback(
    (question: string) => {
      const { activeStoryId: storyId, selectedFilePath: filePath } = latest.current;
      send({ type: "ask_started" }, async ({ generation, scope }) => ({
        type: "answered",
        generation,
        storyId: storyId ?? null,
        answer: await askReviewQuestion(repoPath, question, { scope, storyId, filePath }),
      }));
    },
    [repoPath, send],
  );

  const jumpToFile = useCallback((relPath: string) => {
    const owner = ownerStoryOfFile(latest.current, relPath);
    if (owner) {
      dispatch({ type: "story_selected", storyId: owner.id, relPath });
    }
  }, []);

  const stepStory = useCallback((delta: 1 | -1) => {
    const next = adjacentStoryId(latest.current, delta);
    if (next) {
      dispatch({ type: "story_selected", storyId: next });
    }
  }, []);

  const reviewedStoryIds = useMemo(() => new Set(state.progress?.reviewed_story_ids ?? []), [state.progress]);
  const reviewedFilePaths = useMemo(() => new Set(state.progress?.reviewed_file_paths ?? []), [state.progress]);

  return {
    state,
    activeStory: selectActiveStory(state),
    detail: selectActiveDetail(state),
    activeFileDiff: selectActiveFileDiff(state),
    reviewedStoryIds,
    reviewedFilePaths,
    selectScope: load,
    refresh: () => load(state.scope),
    selectStory: (storyId: string, relPath?: string) => dispatch({ type: "story_selected", storyId, relPath }),
    selectFile: (relPath: string) => dispatch({ type: "file_selected", relPath }),
    selectSymbol: (symbol: ReviewSymbolChange) => dispatch({ type: "symbol_selected", symbol }),
    jumpToFile,
    stepStory,
    setStoryReviewed: (storyId: string, reviewed: boolean) => persistProgress("story", storyId, reviewed),
    setFileReviewed: (relPath: string, reviewed: boolean) => persistProgress("file", relPath, reviewed),
    ask,
  };
}
