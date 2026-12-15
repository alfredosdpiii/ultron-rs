from __future__ import annotations

import asyncio
import importlib
import sys
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

autoreview_api = importlib.import_module("autoreview_api")
autoreview_api_verify = importlib.import_module("autoreview_api_verify")
infer_api = importlib.import_module("infer_api")
review_api_stages = importlib.import_module("review_api_stages")


def _finding(
    file: str,
    line: int,
    claim: str,
    *,
    source: str = "fast",
    category: str = "security",
    level: str = "high",
) -> dict[str, Any]:
    return {
        "file": file,
        "line": line,
        "claim": claim,
        "source": source,
        "category": category,
        "level": level,
    }


class StaticDedupClaimSimilarityTest(unittest.TestCase):
    def test_same_line_unrelated_static_warning_does_not_swallow_finding(self) -> None:
        static_item = _finding(
            "app/readiness.py",
            550,
            "Function `record_readiness` has cyclomatic complexity 14 (limit 10).",
            source="static:loki",
            category="maintainability",
            level="low",
        )
        security_finding = _finding(
            "app/readiness.py",
            550,
            "`record_readiness` mutates readiness status without writing an AuditLog entry.",
            source="fast",
            category="security",
            level="high",
        )

        self.assertIsNone(
            autoreview_api_verify._find_static_twin(security_finding, [static_item]),
            "an unrelated static complexity warning on the same line must not swallow a security finding",
        )

        contradicted: list[dict[str, Any]] = []
        duplicates: list[dict[str, Any]] = []
        dropped, dupe_count = autoreview_api_verify._check_static_filter(
            security_finding,
            static_ids=set(),
            found_static=[static_item],
            static_out=None,
            contradicted=contradicted,
            duplicate_records=duplicates,
        )
        self.assertFalse(dropped, "unrelated security finding must survive static dedup")
        self.assertEqual(dupe_count, 0)
        self.assertEqual(duplicates, [])
        self.assertFalse(
            review_api_stages._is_static_duplicate(security_finding, [static_item]),
            "review_api_stages static dedup must also require claim similarity on the same line",
        )

    def test_same_line_similar_claim_still_deduplicates(self) -> None:
        static_item = _finding(
            "app/calc.py",
            42,
            "Undefined name `total_count` referenced in compute_average.",
            source="static:lint",
            category="correctness",
        )
        model_finding = _finding(
            "app/calc.py",
            42,
            "compute_average references undefined name `total_count`.",
            source="fast",
            category="correctness",
        )

        twin = autoreview_api_verify._find_static_twin(model_finding, [static_item])
        self.assertIs(twin, static_item, "same-line findings with similar claims must deduplicate")
        self.assertTrue(
            review_api_stages._is_static_duplicate(model_finding, [static_item]),
            "review_api_stages must still deduplicate same-line similar claims",
        )

    def test_nearby_line_similar_claim_deduplicates_within_window_only(self) -> None:
        static_item = _finding(
            "app/calc.py",
            42,
            "Undefined name `total_count` referenced in compute_average.",
            source="static:lint",
            category="correctness",
        )
        within_window = _finding(
            "app/calc.py",
            42 + autoreview_api_verify.EARLIER_WINDOW,
            "compute_average references undefined name `total_count`.",
        )
        outside_window = _finding(
            "app/calc.py",
            42 + autoreview_api_verify.EARLIER_WINDOW + 1,
            "compute_average references undefined name `total_count`.",
        )

        self.assertIs(
            autoreview_api_verify._find_static_twin(within_window, [static_item]),
            static_item,
            "similar claim within EARLIER_WINDOW must deduplicate",
        )
        self.assertIsNone(
            autoreview_api_verify._find_static_twin(outside_window, [static_item]),
            "similar claim outside EARLIER_WINDOW must not deduplicate",
        )


class _ScriptedRlm:
    def __init__(self, responses: list[Any]) -> None:
        self._responses = list(responses)
        self.calls = 0

    async def map(self, tasks: list[str], items: list[Any], **_options: Any) -> list[Any]:
        self.calls += 1
        return [self._responses.pop(0)]


class _SleepRecorder:
    def __init__(self) -> None:
        self.delays: list[float] = []

    async def __call__(self, delay: float) -> None:
        self.delays.append(delay)


def _run_frame(responses: list[Any], model: str) -> tuple[list[Any], _ScriptedRlm, _SleepRecorder, Any]:
    rlm = _ScriptedRlm(responses)
    sleeper = _SleepRecorder()
    frames = autoreview_api.Frames(
        rlm,
        cap=None,
        usage=autoreview_api._Usage(),
        retry_base_s=0.1,
        sleep=sleeper,
        rng=lambda: 0.5,
    )
    results = asyncio.run(
        frames.run(
            "verify",
            [("f1", "check", "payload")],
            contract=None,
            model=model,
            thinking=None,
        )
    )
    return results, rlm, sleeper, frames


class TransientAgyUnknownModelIdTest(unittest.TestCase):
    def test_agy_unknown_model_id_is_transient_case_insensitively(self) -> None:
        cases = (
            "agy (code -32602): Unknown model ID: claude-opus-4-6",
            "agy (code -32602): unknown model id: gemini-3-pro",
            "AGY (CODE -32602): UNKNOWN MODEL ID",
        )
        for error in cases:
            with self.subTest(error=error):
                self.assertTrue(
                    autoreview_api.is_transient(infer_api.FrameError({"error": error})),
                    f"expected transient retry for {error!r}",
                )

    def test_non_agy_32602_and_quota_errors_remain_non_retryable(self) -> None:
        non_transient = (
            "rpc (code -32602): Unknown model ID: claude-opus-4-6",
            "mcp (code -32602): Invalid params",
            "agy (code -32602): Invalid params",
            "insufficient_quota: billing limit reached",
            "You exceeded your current quota, please check your plan",
        )
        for error in non_transient:
            with self.subTest(error=error):
                self.assertFalse(
                    autoreview_api.is_transient(infer_api.FrameError({"error": error})),
                    f"must not retry non-transient error {error!r}",
                )

    def test_frames_retries_agy_unknown_model_id_and_recovers(self) -> None:
        results, rlm, sleeper, frames = _run_frame(
            [
                infer_api.FrameError({"error": "agy (code -32602): Unknown model ID: gemini-3-pro"}),
                {"verdict": "confirmed"},
            ],
            "agy/gemini-3-pro",
        )
        self.assertEqual(results, [{"verdict": "confirmed"}])
        self.assertEqual(rlm.calls, 2, "must retry transient agy -32602 cold-start blip")
        self.assertEqual(len(sleeper.delays), 1)
        self.assertEqual(frames.timings[0]["retries"], 1)
        self.assertEqual(frames.timings[0]["status"], "ok")

    def test_frames_caps_retries_at_max_retries_and_skips_non_agy_32602(self) -> None:
        transient_results, transient_rlm, _, transient_frames = _run_frame(
            [infer_api.FrameError({"error": "agy (code -32602): Unknown model ID: m"})]
            * (autoreview_api.MAX_RETRIES + 2),
            "agy/m",
        )
        self.assertIsInstance(transient_results[0], infer_api.FrameError)
        self.assertEqual(transient_rlm.calls, autoreview_api.MAX_RETRIES + 1)
        self.assertEqual(transient_frames.timings[0]["retries"], autoreview_api.MAX_RETRIES)

        non_retry_results, non_retry_rlm, _, non_retry_frames = _run_frame(
            [infer_api.FrameError({"error": "rpc (code -32602): Unknown model ID: m"})],
            "other/m",
        )
        self.assertIsInstance(non_retry_results[0], infer_api.FrameError)
        self.assertEqual(non_retry_rlm.calls, 1)
        self.assertEqual(non_retry_frames.timings[0]["retries"], 0)


if __name__ == "__main__":
    unittest.main()
