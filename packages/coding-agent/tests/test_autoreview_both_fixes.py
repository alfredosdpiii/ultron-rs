from __future__ import annotations

import importlib
import sys
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

autoreview_api_pipeline = importlib.import_module("autoreview_api_pipeline")
autoreview_api_pipeline_helpers = importlib.import_module("autoreview_api_pipeline_helpers")
autoreview_api_rules = importlib.import_module("autoreview_api_rules")
autoreview_deep_findings = importlib.import_module("autoreview_deep_findings")
autoreview_reference_parsers = importlib.import_module("autoreview_reference_parsers")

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


if __name__ == "__main__":
    unittest.main()
