import { useMemo, useState } from "react";
import { Check, FileCode2, Layers } from "lucide-react";
import type { ReviewFileSummary, ReviewStory } from "../../reviewTypes";

export interface ReviewStoryNavProps {
  stories: ReviewStory[];
  activeStoryId: string | null;
  selectedFilePath: string | null;
  reviewedStoryIds: Set<string>;
  reviewedFilePaths: Set<string>;
  filterText: string;
  onlySinceLastReview: boolean;
  onSelectStory: (storyId: string) => void;
  onSelectFileFromAll: (storyId: string, relPath: string) => void;
  onToggleStoryReviewed: (storyId: string, reviewed: boolean) => void;
}

type NavTab = "stories" | "files";

interface FlatFileEntry {
  storyId: string;
  file: ReviewFileSummary;
}

function collectFlatFiles(stories: ReviewStory[], query: string, onlySince: boolean): FlatFileEntry[] {
  const out: FlatFileEntry[] = [];
  for (const story of stories) {
    const titleHit = query.length > 0 && story.title.toLowerCase().includes(query);
    for (const file of story.files) {
      if (onlySince && !file.changed_since_last_review) {
        continue;
      }
      if (query && !titleHit && !file.path.toLowerCase().includes(query)) {
        continue;
      }
      out.push({ storyId: story.id, file });
    }
  }
  return out;
}

function storyMatchesFilter(story: ReviewStory, query: string, onlySince: boolean): boolean {
  if (onlySince && !story.changed_since_last_review) {
    return false;
  }
  if (!query) {
    return true;
  }
  const haystack = `${story.title}
${story.intent}
${story.intent_source}`.toLowerCase();
  return haystack.includes(query) || story.files.some((f) => f.path.toLowerCase().includes(query));
}

function StoryCard(props: {
  story: ReviewStory;
  index: number;
  total: number;
  isActive: boolean;
  isReviewed: boolean;
  onSelect: () => void;
  onToggleReviewed: () => void;
}) {
  const { story } = props;
  return (
    <div
      className={`rounded-lg border p-2.5 transition-colors ${
        props.isActive ? "border-[#ece8e0] bg-[#1c1c1a]" : "border-[#262623] bg-[#151513] hover:border-[#474540]"
      }`}
    >
      <div className="flex items-start gap-2">
        <button
          type="button"
          onClick={props.onToggleReviewed}
          aria-label={props.isReviewed ? `Mark ${story.title} unreviewed` : `Mark ${story.title} reviewed`}
          className={`mt-0.5 flex h-4 w-4 shrink-0 items-center justify-center rounded border ${
            props.isReviewed
              ? "border-[#7dc991] bg-[#1a3322] text-[#7dc991]"
              : "border-[#3c3a35] bg-[#0e0e0d] text-transparent hover:border-[#8d887f]"
          }`}
        >
          <Check className="h-3 w-3" />
        </button>
        <button type="button" onClick={props.onSelect} className="min-w-0 flex-1 text-left">
          <div className="flex items-center justify-between gap-1.5">
            <span className={`line-clamp-2 text-xs font-medium leading-snug ${props.isReviewed ? "text-[#9c968c]" : "text-[#ece8e0]"}`}>
              {story.title}
            </span>
            <span className="shrink-0 font-mono text-[10px] text-[#78746c]">
              {props.index + 1}/{props.total}
            </span>
          </div>
          <div className="mt-1 flex flex-wrap items-center gap-1.5 font-mono text-[10px] text-[#8d887f]">
            <span className="max-w-36 truncate">{story.intent_source}</span>
            <span>·</span>
            <span>{story.files.length}f</span>
            <span className="text-[#7dc991]">+{story.total_additions}</span>
            <span className="text-[#e58282]">-{story.total_deletions}</span>
            {story.changed_since_last_review && (
              <span className="rounded bg-[#2d2412] px-1 text-[#f2c97d]">updated</span>
            )}
          </div>
        </button>
      </div>
    </div>
  );
}

function AllFilesList(props: {
  entries: FlatFileEntry[];
  selectedFilePath: string | null;
  reviewedFilePaths: Set<string>;
  onSelectFile: (storyId: string, relPath: string) => void;
}) {
  if (props.entries.length === 0) {
    return <p className="p-2 text-xs text-[#8d887f]">No changed files match the filter.</p>;
  }
  return (
    <div className="space-y-1">
      {props.entries.slice(0, 300).map(({ storyId, file }) => {
        const active = file.path === props.selectedFilePath;
        const done = props.reviewedFilePaths.has(file.path);
        return (
          <button
            key={`${storyId}:${file.path}`}
            type="button"
            onClick={() => props.onSelectFile(storyId, file.path)}
            className={`flex w-full items-center justify-between gap-2 rounded border px-2 py-1.5 text-left font-mono text-[11px] ${
              active
                ? "border-[#ece8e0] bg-[#1e1e1b] text-[#ece8e0]"
                : "border-transparent bg-[#151513] text-[#c7c2b8] hover:border-[#3c3a35]"
            }`}
          >
            <span className="flex min-w-0 items-center gap-1.5">
              <span className="w-3.5 shrink-0 text-center text-[10px] text-[#9c968c]">{file.status}</span>
              <span className={`truncate ${done ? "line-through opacity-65" : ""}`} title={file.path}>
                {file.path}
              </span>
            </span>
            <span className="shrink-0 text-[10px]">
              <span className="text-[#7dc991]">+{file.additions}</span>{" "}
              <span className="text-[#e58282]">-{file.deletions}</span>
            </span>
          </button>
        );
      })}
      {props.entries.length > 300 && (
        <p className="px-2 py-1 text-[11px] text-[#8d887f]">
          Showing first 300 of {props.entries.length} files — use Filter to reach any file.
        </p>
      )}
    </div>
  );
}

export function ReviewStoryNav(props: ReviewStoryNavProps) {
  const [tab, setTab] = useState<NavTab>("stories");
  const query = props.filterText.trim().toLowerCase();

  const visibleStories = useMemo(
    () => props.stories.filter((s) => storyMatchesFilter(s, query, props.onlySinceLastReview)),
    [props.stories, query, props.onlySinceLastReview],
  );

  const flatFiles = useMemo(
    () => collectFlatFiles(props.stories, query, props.onlySinceLastReview),
    [props.stories, query, props.onlySinceLastReview],
  );

  return (
    <aside className="flex w-72 shrink-0 flex-col border-r border-[#242421] bg-[#121211] max-lg:max-h-56 max-lg:w-full max-lg:shrink-0 max-lg:border-b max-lg:border-r-0">
      <div className="flex items-center justify-between gap-1 border-b border-[#242421] px-2.5 py-2">
        <div className="flex rounded border border-[#2a2a27] bg-[#0e0e0d] p-0.5 text-[11px]">
          <button
            type="button"
            onClick={() => setTab("stories")}
            className={`inline-flex items-center gap-1 rounded px-2 py-0.5 ${
              tab === "stories" ? "bg-[#ece8e0] font-medium text-[#111110]" : "text-[#9c968c] hover:text-[#ece8e0]"
            }`}
          >
            <Layers className="h-3 w-3" />
            Stories ({visibleStories.length})
          </button>
          <button
            type="button"
            onClick={() => setTab("files")}
            className={`inline-flex items-center gap-1 rounded px-2 py-0.5 ${
              tab === "files" ? "bg-[#ece8e0] font-medium text-[#111110]" : "text-[#9c968c] hover:text-[#ece8e0]"
            }`}
          >
            <FileCode2 className="h-3 w-3" />
            All files ({flatFiles.length})
          </button>
        </div>
        <span className="font-mono text-[10px] text-[#78746c]">J / K</span>
      </div>

      <div className="flex-1 overflow-y-auto p-2">
        {tab === "stories" ? (
          visibleStories.length === 0 ? (
            <p className="p-2 text-xs text-[#8d887f]">No stories match the current filter.</p>
          ) : (
            <div className="space-y-1.5">
              {visibleStories.map((story, idx) => (
                <StoryCard
                  key={story.id}
                  story={story}
                  index={idx}
                  total={visibleStories.length}
                  isActive={story.id === props.activeStoryId}
                  isReviewed={props.reviewedStoryIds.has(story.id)}
                  onSelect={() => props.onSelectStory(story.id)}
                  onToggleReviewed={() => props.onToggleStoryReviewed(story.id, !props.reviewedStoryIds.has(story.id))}
                />
              ))}
            </div>
          )
        ) : (
          <AllFilesList
            entries={flatFiles}
            selectedFilePath={props.selectedFilePath}
            reviewedFilePaths={props.reviewedFilePaths}
            onSelectFile={props.onSelectFileFromAll}
          />
        )}
      </div>
    </aside>
  );
}
