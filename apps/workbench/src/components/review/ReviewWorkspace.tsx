import { useState } from "react";
import { AlertTriangle, Loader2 } from "lucide-react";
import { useReviewWorkspace } from "../../hooks/useReviewWorkspace";
import { useStoryStepKeys } from "../../hooks/useStoryStepKeys";
import type { ReviewSession } from "../../reviewTypes";
import { ReviewDiffStage } from "./ReviewDiffStage";
import { ReviewEvidencePanel } from "./ReviewEvidencePanel";
import { ReviewScopeBar } from "./ReviewScopeBar";
import { ReviewStoryNav } from "./ReviewStoryNav";
import { UiCoveragePanel, UiCoverageToolbar } from "./UiCoverage";

export interface ReviewWorkspaceProps {
  active: boolean;
  repoPath: string | undefined;
  embeddedInAel?: boolean;
  onOpenInMap: (componentId: string, filePath: string, symbolName?: string) => void;
}

function StateMessage({ session, loading }: { session: ReviewSession | null; loading: boolean }) {
  if (loading && !session) {
    return (
      <div className="flex items-center gap-2 p-6 text-xs text-[#9c968c]">
        <Loader2 className="h-4 w-4 animate-spin" />
        Resolving review scope and building stories…
      </div>
    );
  }
  if (session?.availability === "unavailable") {
    return (
      <div className="m-6 max-w-xl rounded border border-[#4b4125] bg-[#211c11] p-4 text-xs text-[#f0cb7e]">
        <p className="flex items-center gap-2 font-medium">
          <AlertTriangle className="h-4 w-4" />
          Review unavailable
        </p>
        <p className="mt-2 text-[#d6c48f]">{session.unavailable_reason}</p>
        {session.hint && <p className="mt-2 text-[#9c968c]">{session.hint}</p>}
      </div>
    );
  }
  return (
    <p className="m-6 text-xs text-[#9c968c]">
      No changes in this scope. Pick another scope above, such as the branch merge-base or local changes.
    </p>
  );
}

export function ReviewWorkspace({
  active,
  repoPath,
  embeddedInAel = false,
  onOpenInMap,
}: ReviewWorkspaceProps) {
  const review = useReviewWorkspace(repoPath);
  const { state, activeStory, detail, stepStory } = review;
  const [filterText, setFilterText] = useState("");
  const [onlySinceLastReview, setOnlySinceLastReview] = useState(false);
  const [reviewMode, setReviewMode] = useState<"diff" | "screens">("diff");
  const effectiveMode = embeddedInAel ? "diff" : reviewMode;

  useStoryStepKeys(active && effectiveMode === "diff", stepStory);

  const toggleSinceLastReview = () => setOnlySinceLastReview((only) => !only);
  const filters = { filterText, onlySinceLastReview };
  const stories = state.session?.stories ?? [];

  return (
    <div className={active ? "flex min-h-0 min-w-0 flex-1 flex-col bg-[#0e0e0d]" : "hidden"}>
      {!embeddedInAel && (
        <UiCoverageToolbar mode={reviewMode} repoPath={repoPath} onModeChange={setReviewMode} />
      )}
      {effectiveMode === "screens" ? (
        <UiCoveragePanel key={repoPath ?? "default"} repoPath={repoPath} />
      ) : (
        <>
          <ReviewScopeBar
            session={state.session}
            loading={state.loading}
            reviewedCount={review.reviewedStoryIds.size}
            {...filters}
            onFilterTextChange={setFilterText}
            onToggleSinceLastReview={toggleSinceLastReview}
            onSelectScope={review.selectScope}
            onRefresh={review.refresh}
          />
          {state.error && (
            <div className="border-b border-[#5c2c2c] bg-[#241313] px-3 py-1.5 text-xs text-[#f09292]">
              {state.error}
            </div>
          )}
          {!activeStory || stories.length === 0 ? (
            <StateMessage session={state.session} loading={state.loading} />
          ) : (
            <div className="flex min-h-0 flex-1 max-lg:flex-col max-lg:overflow-y-auto">
              <ReviewStoryNav
                stories={stories}
                activeStoryId={activeStory.id}
                selectedFilePath={state.selectedFilePath}
                reviewedStoryIds={review.reviewedStoryIds}
                reviewedFilePaths={review.reviewedFilePaths}
                {...filters}
                onSelectStory={review.selectStory}
                onSelectFileFromAll={review.selectStory}
                onToggleStoryReviewed={review.setStoryReviewed}
              />
              <ReviewDiffStage
                story={activeStory}
                detail={detail}
                detailLoading={state.detailLoading}
                selectedFilePath={state.selectedFilePath}
                activeFileDiff={review.activeFileDiff}
                fileDiffLoading={state.fileDiffLoading}
                highlightedHunkIdx={state.highlightedHunkIdx}
                activeSymbolId={state.activeSymbolId}
                isStoryReviewed={review.reviewedStoryIds.has(activeStory.id)}
                reviewedFilePaths={review.reviewedFilePaths}
                onToggleStoryReviewed={() =>
                  review.setStoryReviewed(activeStory.id, !review.reviewedStoryIds.has(activeStory.id))
                }
                onToggleFileReviewed={review.setFileReviewed}
                onSelectFile={review.selectFile}
                onSelectSymbol={review.selectSymbol}
                onOpenInMap={onOpenInMap}
              />
              <ReviewEvidencePanel
                detail={detail}
                answer={state.answer}
                asking={state.asking}
                onAskQuestion={review.ask}
                onJumpToFile={review.jumpToFile}
              />
            </div>
          )}
        </>
      )}
    </div>
  );
}
