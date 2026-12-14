import assert from "node:assert/strict";
import { test } from "node:test";
import {
  adjacentStoryId,
  initialReviewState,
  reviewReducer,
  selectActiveFileDiff,
  type ReviewState,
} from "./reviewState.ts";
import type { ReviewFileDiff, ReviewSession, ReviewStory, ReviewStoryDetail } from "../reviewTypes.ts";

function file(path: string) {
  return { path, old_path: null, status: "M", additions: 1, deletions: 0, is_binary: false, is_test: false } as never;
}

function story(id: string, paths: string[]): ReviewStory {
  return { id, title: id, intent: id, commits: [], files: paths.map(file) } as never;
}

function detail(storyId: string, diffPaths: string[]): ReviewStoryDetail {
  return {
    story_id: storyId,
    file_diffs: diffPaths.map((path) => ({ path }) as ReviewFileDiff),
    changed_symbols: [],
  } as never;
}

function session(stories: ReviewStory[], active: string | null, initial: ReviewStoryDetail | null): ReviewSession {
  return {
    stories,
    commits: [],
    active_story_id: active,
    initial_detail: initial,
    progress: { progress_key: "k", scope_key: "s", reviewed_story_ids: [], reviewed_file_paths: [], notes: {} },
  } as never;
}

function loaded(): ReviewState {
  const s = initialReviewState();
  const started = reviewReducer(s, { type: "load_started", generation: 1, scope: undefined });
  const stories = [story("a", ["a1.rs", "a2.rs"]), story("b", ["b1.rs"])];
  return reviewReducer(started, {
    type: "session_loaded",
    generation: started.generation,
    session: session(stories, "a", detail("a", ["a1.rs"])),
  });
}

test("session load selects the active story, its first file, and seeds detail", () => {
  const state = loaded();
  assert.equal(state.activeStoryId, "a");
  assert.equal(state.selectedFilePath, "a1.rs");
  assert.equal(state.details.a?.story_id, "a");
  assert.equal(state.loading, false);
});

test("results from a superseded scope load are dropped", () => {
  const first = reviewReducer(initialReviewState(), { type: "load_started", generation: 1, scope: undefined });
  const second = reviewReducer(first, { type: "load_started", generation: 2, scope: { scopeKind: "latest" } });
  const afterStale = reviewReducer(second, {
    type: "session_loaded",
    generation: first.generation,
    session: session([story("x", ["x.rs"])], "x", null),
  });
  assert.equal(afterStale.session, null);
  assert.equal(afterStale.loading, true);
  assert.deepEqual(afterStale.scope, { scopeKind: "latest" });
});

test("selecting a story resets symbol, hunk and answer and picks its first file", () => {
  const dirty = reviewReducer(loaded(), { type: "answered", generation: loaded().generation, answer: {} as never });
  const withSymbol = reviewReducer(dirty, {
    type: "symbol_selected",
    symbol: { id: "sym", file: "a2.rs", hunk_indices: [3] } as never,
  });
  const next = reviewReducer(withSymbol, { type: "story_selected", storyId: "b" });
  assert.equal(next.activeStoryId, "b");
  assert.equal(next.selectedFilePath, "b1.rs");
  assert.equal(next.activeSymbolId, null);
  assert.equal(next.highlightedHunkIdx, null);
  assert.equal(next.answer, null);
});

test("selecting a symbol jumps to its file and first hunk", () => {
  const next = reviewReducer(loaded(), {
    type: "symbol_selected",
    symbol: { id: "sym", file: "a2.rs", hunk_indices: [2, 5] } as never,
  });
  assert.equal(next.selectedFilePath, "a2.rs");
  assert.equal(next.highlightedHunkIdx, 2);
  assert.equal(next.activeSymbolId, "sym");
});

test("active diff comes from story detail first, then the lazy per-file cache", () => {
  let state = loaded();
  assert.equal(selectActiveFileDiff(state)?.path, "a1.rs");
  state = reviewReducer(state, { type: "file_selected", relPath: "a2.rs" });
  assert.equal(selectActiveFileDiff(state), null);
  state = reviewReducer(state, {
    type: "file_diff_loaded",
    generation: state.generation,
    diff: { path: "a2.rs" } as ReviewFileDiff,
  });
  assert.equal(selectActiveFileDiff(state)?.path, "a2.rs");
});

test("adjacent story stops at both ends", () => {
  const state = loaded();
  assert.equal(adjacentStoryId(state, 1), "b");
  assert.equal(adjacentStoryId(state, -1), null);
  const atEnd = reviewReducer(state, { type: "story_selected", storyId: "b" });
  assert.equal(adjacentStoryId(atEnd, 1), null);
});

test("a progress save for a superseded progress key is dropped", () => {
  const state = loaded();
  const stale = { ...state.progress!, progress_key: "other-revision", reviewed_story_ids: ["a"] };
  assert.equal(reviewReducer(state, { type: "progress_saved", progress: stale }), state);
  const current = { ...state.progress!, reviewed_story_ids: ["a"] };
  assert.deepEqual(reviewReducer(state, { type: "progress_saved", progress: current }).progress?.reviewed_story_ids, ["a"]);
});

test("an answer for a story that is no longer active is dropped", () => {
  const asked = reviewReducer(loaded(), { type: "ask_started" });
  const moved = reviewReducer(asked, { type: "story_selected", storyId: "b" });
  assert.equal(moved.asking, false);
  const answer = { question: "q", answer: "a" } as never;
  const late = reviewReducer(moved, { type: "answered", generation: moved.generation, storyId: "a", answer });
  assert.equal(late.answer, null);
  const fresh = reviewReducer(moved, { type: "answered", generation: moved.generation, storyId: "b", answer });
  assert.equal(fresh.answer, answer);
});
