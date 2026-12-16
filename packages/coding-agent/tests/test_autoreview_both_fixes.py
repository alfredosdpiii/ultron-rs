from __future__ import annotations

import importlib
import sys
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

autoreview_api = importlib.import_module("autoreview_api")
autoreview_api_pipeline = importlib.import_module("autoreview_api_pipeline")
autoreview_api_pipeline_helpers = importlib.import_module("autoreview_api_pipeline_helpers")
autoreview_api_rules = importlib.import_module("autoreview_api_rules")
autoreview_deep_findings = importlib.import_module("autoreview_deep_findings")
autoreview_reference_parsers = importlib.import_module("autoreview_reference_parsers")
review_api = importlib.import_module("review_api")
review_api_stages = importlib.import_module("review_api_stages")
review_api_types = importlib.import_module("review_api_types")

_SAMPLE_TS = """export interface FeedbackOptions {
  limit: number;
}

export type FeedbackKind = "feedback" | "answer";

export enum FeedbackStatus {
  Pending = "pending",
}

export const MAX_BATCH = 50;

export const normalizeKind = (raw: string) => {
  const trimmed = raw.trim();
  let fallback = "feedback";
  return trimmed || fallback;
};

export function topLevelHelper(
  input: string,
  opts: { strict: boolean },
): string {
  const localConst = input.toLowerCase();
  var legacyFlag = opts.strict;
  const innerArrow = (v: string) => v.trim();
  function nestedFn() {
    return localConst;
  }
  return legacyFlag ? innerArrow(nestedFn()) : localConst;
}

export class FeedbackManagementService {
  private readonly logger = createLogger();

  async sendApprovedFeedbackToML(
    feedbackIds: string[],
    options: { dryRun: boolean },
  ): Promise<{ sent: number }> {
    const reply = options.dryRun ? null : "ok";
    const skip = feedbackIds.length === 0;
    const idsOf = (kind: FeedbackKind) => feedbackIds.filter((id) => Boolean(kind && id));
    const clearable = (value: string | null | undefined) => (value === "" ? null : value);
    let counter = 0;
    if (!skip && reply) {
      counter += idsOf("feedback").length + (clearable(reply) ? 1 : 0);
    }
    return { sent: counter };
  }

  private isEnabled(): boolean {
    const enabled = true;
    return enabled;
  }
}
"""


def _finding(
    file: str,
    line: int,
    claim: str,
    *,
    category: str = "correctness",
    level: str = "high",
    source: str = "fast",
    reviewers: list[str] | None = None,
    confidence: float = 0.85,
    **extra: Any,
) -> dict[str, Any]:
    item: dict[str, Any] = {
        "file": file,
        "line": line,
        "claim": claim,
        "category": category,
        "level": level,
        "source": source,
        "reviewers": list(reviewers or ["correctness"]),
        "confidence": confidence,
    }
    item.update(extra)
    return item


class ClaimAwareProximityDedupeTest(unittest.TestCase):
    def test_dedupe_fast_keeps_distinct_nearby_findings_and_merges_similar(self) -> None:
        items = [
            _finding("src/service.ts", 100, "Null pointer dereference when session token header is absent on retry.", reviewers=["a"]),
            _finding("src/service.ts", 103, "Transaction rollback skips audit table cleanup leaving orphaned lock rows.", reviewers=["b"]),
            _finding("src/service.ts", 102, "Session token header absent on retry causes null pointer dereference.", reviewers=["c"]),
        ]
        records: list[dict[str, Any]] = []
        merged = autoreview_api_rules.dedupe_fast(items, records)
        self.assertEqual(len(merged), 2, "distinct neighboring findings within 5 lines must not collapse in dedupe_fast")
        self.assertEqual(len(records), 1, "only the similar-claim neighbor should be recorded as a fast duplicate")

    def test_deep_merge_keeps_distinct_nearby_in_both_directions(self) -> None:
        fast_item = _finding("src/service.ts", 200, "Pagination offset overflows integer limit when page exceeds maximum bound.")
        deep_items = [
            _finding("src/service.ts", 203, "Webhook signature verification ignores timestamp skew allowing replay attacks.", source="deep:security", beyond_diff=False),
            _finding("src/service.ts", 204, "Cache invalidation omits tenant prefix causing cross-organization stale reads.", source="deep:data", beyond_diff=True),
        ]
        records: list[dict[str, Any]] = []
        merged, dupes = autoreview_deep_findings.merge([fast_item], deep_items, records)
        self.assertEqual(len(merged), 3, "distinct nearby findings must survive deep-into-fast and fast-into-deep")
        self.assertEqual(dupes, 0, "no distinct nearby findings should be counted as duplicates")
        self.assertEqual(records, [])

    def test_deep_merge_merges_similar_claims_in_both_directions(self) -> None:
        fast_items = [
            _finding("src/service.ts", 300, "Pagination offset overflows integer limit when page exceeds maximum bound."),
            _finding("src/service.ts", 400, "Cache invalidation omits tenant prefix causing cross-organization stale reads."),
        ]
        deep_items = [
            _finding("src/service.ts", 302, "Integer limit overflow in pagination offset when page exceeds maximum bound.", source="deep:correctness", beyond_diff=False),
            _finding("src/service.ts", 403, "Cross-organization stale reads because cache invalidation omits tenant prefix.", source="deep:data", beyond_diff=True),
        ]
        records: list[dict[str, Any]] = []
        merged, dupes = autoreview_deep_findings.merge(fast_items, deep_items, records)
        self.assertEqual(len(merged), 2, "similar nearby deep/fast pairs should merge")
        self.assertEqual(dupes, 2)
        self.assertEqual({r["stage"] for r in records}, {"deep-into-fast", "fast-into-deep"})

    def test_early_verify_duplicate_requires_claim_similarity(self) -> None:
        pool = [_finding("src/service.ts", 500, "SQL query concatenates raw filter string without parameter binding.", category="security")]
        distinct = _finding("src/service.ts", 502, "Missing authorization check lets non-admin caller archive organization records.", category="security")
        similar = _finding("src/service.ts", 503, "Raw filter string concatenated into SQL query without parameter binding.", category="security")
        self.assertFalse(
            autoreview_api_pipeline_helpers._is_early_verify_duplicate(distinct, pool),
            "distinct same-category finding within 5 lines must not be skipped as early-verify duplicate",
        )
        self.assertTrue(
            autoreview_api_pipeline_helpers._is_early_verify_duplicate(similar, pool),
            "similar-claim finding within 5 lines should still be deduplicated",
        )

    def test_find_hybrid_twin_requires_claim_similarity(self) -> None:
        verified = _finding("src/service.ts", 600, "Retry backoff resets delay counter on transient timeout causing tight loop.", verification="confirmed")
        distinct = _finding("src/service.ts", 602, "Batch export drops trailing CSV column whenever feedback notes contain quotes.", source="deep:correctness")
        similar = _finding("src/service.ts", 602, "Delay counter reset during retry backoff on transient timeout causes tight loop.", source="deep:correctness")
        self.assertIsNone(
            autoreview_api_pipeline_helpers._find_hybrid_twin(distinct, [verified]),
            "distinct same-category finding must not inherit another finding's verification",
        )
        self.assertIs(
            autoreview_api_pipeline_helpers._find_hybrid_twin(similar, [verified]),
            verified,
            "similar-claim finding within DEDUPE_WINDOW should inherit verification",
        )


class ScopeAwareTsSymbolScannerTest(unittest.TestCase):
    def test_indexes_module_and_class_symbols_without_local_declarations(self) -> None:
        idx = autoreview_reference_parsers.index_ts("feedback.service.ts", _SAMPLE_TS)
        by_name = {sym.name: sym for sym in idx.symbols}
        expected = (
            "FeedbackOptions", "FeedbackKind", "FeedbackStatus", "MAX_BATCH",
            "normalizeKind", "topLevelHelper", "FeedbackManagementService",
            "sendApprovedFeedbackToML", "isEnabled",
        )
        for name in expected:
            self.assertIn(name, by_name, f"expected top-level or class symbol {name!r} to be indexed")
        self.assertEqual(by_name["sendApprovedFeedbackToML"].qualname, "FeedbackManagementService.sendApprovedFeedbackToML")
        self.assertEqual(by_name["isEnabled"].qualname, "FeedbackManagementService.isEnabled")

        forbidden = (
            "trimmed", "fallback", "localConst", "legacyFlag", "innerArrow",
            "nestedFn", "reply", "skip", "idsOf", "clearable", "counter", "enabled",
        )
        for name in forbidden:
            self.assertNotIn(name, by_name, f"local declaration {name!r} must not be indexed as a symbol")


class RejectedFindingsPayloadTest(unittest.TestCase):
    def test_build_dropped_payload_records_bounded_rejected_findings(self) -> None:
        pipeline = object.__new__(autoreview_api_pipeline.ReviewPipeline)
        pipeline.refuted_leads = []
        pipeline.duplicates = 2
        pipeline.dropped_generic = []
        pipeline.refuted = 1
        pipeline.contradicted = []
        pipeline.duplicate_records = []
        pipeline.rejected = [
            {
                "file": "src/service.ts",
                "line": 42,
                "level": "high",
                "category": "security",
                "claim": "x" * 400,
                "source": "fast",
                "evidence": "y" * 700,
            },
            {},
            {
                "file": "src/other.ts",
                "line": 17,
                "severity": "critical",
                "category": "correctness",
                "claim": "Null dereference on empty payload.",
                "evidence": "Guarded by earlier check on line 12.",
            },
            {},
        ]
        dropped = pipeline._build_dropped_payload(unnamed_preexisting=0)
        self.assertEqual(dropped["rejected"], 4, "dropped.rejected must equal len(self.rejected)")
        self.assertIn("rejectedFindings", dropped, "dropped payload must expose rejectedFindings")
        entries = dropped["rejectedFindings"]
        self.assertEqual(len(entries), 2, "empty placeholder dicts must be omitted")
        first, second = entries
        self.assertEqual(set(first.keys()), {"file", "line", "level", "category", "claim", "source", "evidence"})
        self.assertLessEqual(len(first["claim"]), 240)
        self.assertLessEqual(len(first["evidence"]), 400)
        self.assertEqual(second["level"], "critical")
        self.assertEqual(second["source"], "fast")
        self.assertEqual(second["evidence"], "Guarded by earlier check on line 12.")


class FailedInvestigatorIncompleteTest(unittest.TestCase):
    def test_failed_investigator_marks_incomplete_in_both_mode(self) -> None:
        investigators = [
            {"lens": "security", "status": "failed", "error": "budget_exhausted"},
            {"lens": "correctness", "status": "failed", "error": "timeout"},
        ]
        not_checked: list[str] = []
        incomplete: list[str] = []
        autoreview_api_pipeline_helpers._record_failed_investigators(
            investigators, True, not_checked, incomplete
        )
        self.assertEqual(len(incomplete), 1, "failed deep investigators in both mode must mark review incomplete")
        self.assertIn("2 investigator(s) of the deep pass failed", incomplete[0])
        self.assertEqual(not_checked, [], "failed investigators must not be hidden in not_checked")

    def test_succeeded_investigators_do_not_mark_incomplete(self) -> None:
        investigators = [{"lens": "security", "status": "ok"}]
        not_checked: list[str] = []
        incomplete: list[str] = []
        autoreview_api_pipeline_helpers._record_failed_investigators(
            investigators, True, not_checked, incomplete
        )
        self.assertEqual(incomplete, [])
        self.assertEqual(not_checked, [])


class _ConcurrentMapRlm:
    def __init__(self) -> None:
        import asyncio

        self.seen_budgets: list[int | None] = []
        self._release = asyncio.Event()

    async def map(self, tasks: Any, items: Any, **kwargs: Any) -> list[dict[str, Any]]:
        _ = tasks, items
        budget = kwargs.get("budget")
        self.seen_budgets.append(None if budget is None else budget.tokens)
        if len(self.seen_budgets) == 1:
            await self._release.wait()
        else:
            self._release.set()
        return [{"ok": True}]


class FramesGrantAllocationTest(unittest.TestCase):
    def _frames(self, cap: int | None, spent: int = 0) -> Any:
        usage = autoreview_api._Usage()
        usage.tokens = spent
        return autoreview_api.Frames(object(), cap=cap, usage=usage)

    def test_unlimited_cap_returns_zero_and_no_error(self) -> None:
        frames = self._frames(cap=None)
        self.assertEqual(frames._allocate_grant(50_000), (0, None))

    def test_capped_grant_is_not_clamped_by_frame_grant(self) -> None:
        frames = self._frames(cap=1_500_000, spent=100_000)
        grant, err = frames._allocate_grant(20_000)
        self.assertIsNone(err, "plenty of remaining budget must not fail")
        self.assertEqual(
            grant,
            1_400_000,
            "grant must equal remaining cap - usage.tokens without artificial per-frame ceiling",
        )

    def test_concurrent_frames_do_not_exhaust_each_other_via_over_reservation(self) -> None:
        import asyncio

        async def _run() -> tuple[list[Any], list[int | None]]:
            stub = _ConcurrentMapRlm()
            usage = autoreview_api._Usage()
            frames = autoreview_api.Frames(stub, cap=1_500_000, usage=usage, concurrency=2)
            out = await frames.run(
                "deep",
                [("a", "task", "item" * 100), ("b", "task", "item" * 100)],
                contract={},
                model=None,
                thinking="high",
            )
            return out, stub.seen_budgets

        results, seen_budgets = asyncio.run(_run())
        self.assertEqual(results, [{"ok": True}, {"ok": True}])
        self.assertEqual(seen_budgets, [1_500_000, 1_500_000])

    def test_budget_exhausted_only_when_remaining_below_estimate_plus_min_output(self) -> None:
        frames = self._frames(cap=25_000, spent=4_000)
        grant, err = frames._allocate_grant(20_000)
        self.assertEqual(grant, 0)
        self.assertIsNotNone(err)
        self.assertEqual(err.status, "budget_exhausted")

        frames_ok = self._frames(cap=26_000, spent=4_000)
        grant_ok, err_ok = frames_ok._allocate_grant(20_000)
        self.assertIsNone(err_ok)
        self.assertEqual(grant_ok, 22_000)


class AutoBudgetPlanTest(unittest.TestCase):
    def test_whole_local_review_auto_budget_is_not_capped_at_auto_budget_max(self) -> None:
        big_text = "x" * 16_000
        chunks = [
            review_api_types.Chunk(
                id=i,
                path=f"src/file_{i}.py",
                kind="code",
                status="modified",
                hunks=[],
                text=big_text,
            )
            for i in range(90)
        ]
        scope = review_api_types.Scope(
            label="local",
            files=[],
            read_file=lambda _p: None,
            whole=True,
            pr=None,
        )
        options = review_api_types.Options(budget_tokens=None, only=None)
        reviewers = options.reviewers

        find_budget, plan = review_api_stages._plan_review_budget(scope, options, chunks, reviewers)
        self.assertIsNotNone(options.budget_tokens)
        assert options.budget_tokens is not None
        self.assertGreater(
            options.budget_tokens,
            review_api_types.AUTO_BUDGET_MAX,
            "whole local review without --budget must not be capped at AUTO_BUDGET_MAX",
        )
        self.assertEqual(plan["dropped"], [], "no finder passes should be dropped when no --budget cap was requested")
        self.assertGreater(find_budget, int(review_api_types.AUTO_BUDGET_MAX * review_api_types.FIND_SHARE))
        self.assertEqual(review_api.AUTO_BUDGET_MAX, review_api_types.AUTO_BUDGET_MAX)


if __name__ == "__main__":
    unittest.main()
