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
TESTS = Path(__file__).resolve().parent
if str(TESTS) not in sys.path:
    sys.path.insert(0, str(TESTS))

autoreview_api = importlib.import_module("autoreview_api")
infer_api = importlib.import_module("infer_api")
ensemble = importlib.import_module("autoreview_ensemble")
ensemble_judge = importlib.import_module("autoreview_ensemble_judge")
base = importlib.import_module("test_autoreview_ensemble")

OPUS, TERRA = ensemble.DEFAULT_CORE_ANTHROPIC, ensemble.DEFAULT_CORE_OPENAI
SONNET = "claude-subscription/claude-sonnet-5-5"
HAIKU = ensemble.DEFAULT_OPS_ANTHROPIC
OFF_BY_ONE, ZERO_DIVIDE, _done = base.OFF_BY_ONE, base.ZERO_DIVIDE, base._done
SUPPORTED = {"verdict": "supported", "evidence": base.LOOP_QUOTE}
SUPPORTED_GUARD = {"verdict": "supported", "evidence": base.GUARD_QUOTE}


class _Rlm(base._PipelineRlm):
    """The review's `rlm.map`, with the adjudication frames (the ones asking for a `verdict`) recorded and scripted."""

    def __init__(
        self, lanes: dict[str, Any], answers: dict[str, Any] | None = None
    ) -> None:
        super().__init__(lanes)
        self.answers = answers or {}
        self.adjudications: list[tuple[str, str]] = []

    async def map(
        self, tasks: list[str], items: list[Any], **options: Any
    ) -> list[Any]:
        if tasks[0] != ensemble_judge.TASK:
            return await super().map(tasks, items, **options)
        model = str(options.get("model"))
        self.adjudications.append((model, repr(items)))
        reply = self.answers.get(model)
        if isinstance(reply, Exception):
            raise reply
        return [
            infer_api.FrameError({"error": f"{model}: unavailable"})
            if reply is None
            else reply
        ]


def _review(
    lanes: dict[str, Any],
    answers: dict[str, Any] | None = None,
    finders: list[str] | None = None,
) -> tuple[dict[str, Any], _Rlm]:
    world = base._World()
    try:
        rlm = _Rlm(lanes, answers)
        spec: dict[str, Any] = {
            "repoDir": world.root,
            "base": world.base,
            "head": world.head,
            "mode": "ensemble",
            "model": "groq/stub",
        }
        if finders:
            spec["finderModels"] = finders
        return asyncio.run(autoreview_api.run(rlm, spec)), rlm
    finally:
        world.close()


def _by_claim(result: dict[str, Any], claim: str) -> dict[str, Any]:
    return next(item for item in result["findings"] if item["claim"] == claim)


LANES = {OPUS: _done(OFF_BY_ONE), TERRA: _done(), HAIKU: _done()}


class EnsembleAdjudicationTest(unittest.TestCase):
    def test_high_finding_of_an_anthropic_lane_is_judged_by_terra_and_counted(
        self,
    ) -> None:
        result, rlm = _review(LANES, {TERRA: SUPPORTED})
        self.assertEqual([model for model, _ in rlm.adjudications], [TERRA])
        finding = _by_claim(result, OFF_BY_ONE["claim"])
        self.assertEqual(
            (finding["verification"], finding["blind"]), ("confirmed", "supported")
        )
        self.assertEqual(result["blind"]["ensemble"]["asked"], 1)
        self.assertEqual(result["blind"]["ensemble"]["supported"], 1)

    def test_high_finding_of_the_terra_lane_is_judged_by_sonnet(self) -> None:
        result, rlm = _review(
            {OPUS: _done(), TERRA: _done(ZERO_DIVIDE), HAIKU: _done()},
            {SONNET: SUPPORTED_GUARD},
        )
        self.assertEqual([model for model, _ in rlm.adjudications], [SONNET])
        self.assertEqual(_by_claim(result, ZERO_DIVIDE["claim"])["blind"], "supported")

    def test_judge_sees_the_claim_and_code_but_not_the_finders_reasoning(self) -> None:
        _, rlm = _review(LANES, {TERRA: SUPPORTED})
        shown = rlm.adjudications[0][1]
        self.assertIn(OFF_BY_ONE["claim"][:40], shown)
        self.assertIn(
            "range(len(items) - 1)", shown, "the judge must be shown the code"
        )
        for private in (OFF_BY_ONE["scenario"], OFF_BY_ONE["suggested_fix"]):
            self.assertNotIn(
                private, shown, "the finder's reasoning must not reach the judge"
            )

    def test_refutation_demotes_to_uncertain_and_unclear_stays_confirmed_for_review(
        self,
    ) -> None:
        result, _ = _review(
            LANES,
            {
                TERRA: {
                    "verdict": "refuted",
                    "evidence": "    for i in range(len(items) - 1):",
                }
            },
        )
        finding = _by_claim(result, OFF_BY_ONE["claim"])
        self.assertEqual(
            (finding["verification"], finding["blind"]), ("uncertain", "refuted")
        )
        result, _ = _review(LANES, {TERRA: {"verdict": "unclear", "evidence": ""}})
        finding = _by_claim(result, OFF_BY_ONE["claim"])
        self.assertEqual(
            (finding["verification"], finding["blind"]), ("confirmed", "review")
        )

    def test_malformed_or_unquoted_verdicts_prove_nothing(self) -> None:
        invented = "the loop skips the last element"
        replies: list[Any] = [
            {"verdict": "yes", "evidence": base.LOOP_QUOTE},
            "supported",
        ]
        for verdict in ("supported", "refuted"):
            replies += [
                {"verdict": verdict, "evidence": evidence}
                for evidence in ("", "  ", invented, None)
            ]
        for reply in replies:
            result, _ = _review(LANES, {TERRA: reply})
            finding = _by_claim(result, OFF_BY_ONE["claim"])
            self.assertEqual(
                (finding["verification"], finding.get("blind")),
                ("confirmed", None),
                f"{reply!r} must neither demote nor prove the claim",
            )
            self.assertEqual(result["blind"]["ensemble"]["asked"], 0)
            self.assertTrue(
                any("adjudicat" in note for note in result["notChecked"]),
                result["notChecked"],
            )

    def test_quotes_of_the_hunk_the_gutter_or_other_code_are_judged_against_what_was_shown(
        self,
    ) -> None:
        hunk = "    3 -     for i in range(len(items)):\n    3 +     for i in range(len(items) - 1):"
        window = '>    3 |     for i in range(len(items) - 1):\n     4 |         s += items[i]["price"]'
        shown = ensemble_judge.quotes_shown
        for quote in (
            "for i in range(len(items) - 1):",
            "for i in range(len(items)):",
            's += items[i]["price"]',
            '  s  +=   items[i]["price"]',
            "range(len(items) - 1):\n s += items[i]",
        ):
            self.assertTrue(shown(quote, hunk, window), quote)
        for quote in (
            "",
            "   ",
            None,
            7,
            "return total(items) / count",
            "stops one short.",
        ):
            self.assertFalse(shown(quote, hunk, window), repr(quote))

    def test_a_quote_must_be_code_that_is_contiguous_in_one_rendered_source(
        self,
    ) -> None:
        shown = ensemble_judge.quotes_shown
        self.assertFalse(
            shown("|", "---", "  4 | result = 1"), "a gutter alone is not evidence"
        )
        window = "  3 | a = 1\n>  4 | b = 2\n  5 | c = 3\n  6 | d = 4"
        hunk = "    4 +     b = 2\n"
        for blank in (
            "|",
            "---",
            "  4 |",
            ">  4 |",
            "4 | ",
            "+",
            "- ",
            "| |",
            "3 |\n4 |",
        ):
            self.assertFalse(shown(blank, "---", window), repr(blank))
        for placeholder in ("(no hunk)", "(source unavailable)"):
            self.assertFalse(
                shown(placeholder, "(no hunk)", "(source unavailable)"), placeholder
            )
        for skipped in (
            "a = 1\nc = 3",
            "b = 2\nd = 4",
            "  3 | a = 1\n  5 | c = 3",
            "d = 4 a = 1",
        ):
            self.assertFalse(
                shown(skipped, hunk, window), f"{skipped!r} skips a rendered line"
            )
        self.assertFalse(
            shown("b = 2\nc = 3", "    4 +     b = 2", "  5 | c = 3"),
            "hunk and window are not one text",
        )
        for real in (
            "a = 1\nb = 2",
            "  3 | a = 1\n>  4 | b = 2",
            "4 | b = 2",
            "b = 2\nc = 3\nd = 4",
        ):
            self.assertTrue(shown(real, hunk, window), repr(real))
        for wrong in ("9 | b = 2", "  4 | a = 1", ">  3 | b = 2"):
            self.assertFalse(
                shown(wrong, hunk, window),
                f"{wrong!r} has a gutter the source does not render",
            )
        long_window = '>    3 |     for i in range(len(items) - 1):\n     4 |         s += items[i]["price"]'
        for wrapped in (
            "Line 3: `for i in range(len(items) - 1):` stops one short.",
            "```python\nfor i in range(len(items) - 1):\n```\nConfirms the off-by-one.",
        ):
            self.assertTrue(shown(wrapped, hunk, long_window), repr(wrapped))
        for bad_wrapped in (
            "Line 3: `range` is short.",
            "Line 3: `the loop stops one short`.",
        ):
            self.assertFalse(shown(bad_wrapped, hunk, long_window), repr(bad_wrapped))

    def test_only_the_approved_default_pair_is_judged_by_the_actual_lane_model(
        self,
    ) -> None:
        gateway = "cliproxyapi/some-other-model"
        lanes = {
            gateway: _done(OFF_BY_ONE),
            "claude-subscription/other": _done(ZERO_DIVIDE),
        }
        result, rlm = _review(
            lanes, {TERRA: SUPPORTED, SONNET: SUPPORTED_GUARD}, finders=list(lanes)
        )
        self.assertEqual(
            rlm.adjudications,
            [],
            "an arbitrary cliproxyapi/ or claude-subscription/ model has no judge",
        )
        self.assertNotIn("blind", _by_claim(result, OFF_BY_ONE["claim"]))

    def test_every_configured_anthropic_model_is_judged_by_terra_and_terra_by_sonnet(
        self,
    ) -> None:
        judge = ensemble_judge.opposite_model
        self.assertEqual([judge(model) for model in (OPUS, SONNET, HAIKU)], [TERRA] * 3)
        self.assertEqual(judge(TERRA), SONNET)
        for outside in (
            None,
            "",
            "claude-subscription/claude-sonnet-5-50",
            "claude-subscription/claude-sonnet",
            "claude-subscription/claude-haiku-5-5-preview",
            "claude-subscription/other",
            "cliproxyapi/gpt-6.1-terra-mini",
        ):
            self.assertIsNone(judge(outside), repr(outside))

    def test_a_finding_from_a_fallback_model_is_judged_by_the_model_that_actually_ran(
        self,
    ) -> None:
        sonnet_ran, rlm = _review(
            {OPUS: _done(), SONNET: _done(ZERO_DIVIDE), HAIKU: _done()},
            {TERRA: SUPPORTED_GUARD},
        )
        self.assertEqual([model for model, _ in rlm.adjudications], [TERRA])
        self.assertEqual(
            _by_claim(sonnet_ran, ZERO_DIVIDE["claim"])["blind"], "supported"
        )
        haiku_ran, rlm = _review(
            {OPUS: _done(), HAIKU: _done(ZERO_DIVIDE)}, {TERRA: SUPPORTED_GUARD}
        )
        self.assertEqual([model for model, _ in rlm.adjudications], [TERRA])
        self.assertEqual(
            _by_claim(haiku_ran, ZERO_DIVIDE["claim"])["blind"], "supported"
        )

    def test_failed_or_raising_judge_leaves_the_check_visible_and_unproved(
        self,
    ) -> None:
        for answers in ({}, {TERRA: RuntimeError("down")}):
            result, rlm = _review(LANES, answers)
            finding = _by_claim(result, OFF_BY_ONE["claim"])
            self.assertEqual(finding["verification"], "confirmed")
            self.assertNotIn("blind", finding)
            self.assertEqual(result["blind"]["ensemble"]["supported"], 0)
            self.assertTrue(
                any("adjudicat" in note for note in result["notChecked"]),
                result["notChecked"],
            )
            self.assertEqual(
                {model for model, _ in rlm.adjudications},
                {TERRA},
                "no other model may be tried",
            )

    def test_models_outside_the_two_families_never_trigger_a_call(self) -> None:
        groq = {
            "groq/a": _done(OFF_BY_ONE),
            "groq/b": _done(),
            "claude-subscription/claude-sonnet-5-5": _done(),
        }
        result, rlm = _review(
            groq, {TERRA: SUPPORTED, SONNET: SUPPORTED}, finders=["groq/a", "groq/b"]
        )
        self.assertEqual(rlm.adjudications, [])
        finding = _by_claim(result, OFF_BY_ONE["claim"])
        self.assertEqual(finding["verification"], "confirmed")
        self.assertNotIn("blind", finding)
        self.assertTrue(
            any("adjudicat" in note for note in result["notChecked"]),
            result["notChecked"],
        )

    def test_low_severity_and_other_modes_are_not_adjudicated(self) -> None:
        low = dict(OFF_BY_ONE, severity="low", scenario="")
        result, rlm = _review(
            {OPUS: _done(low), TERRA: _done(), HAIKU: _done()}, {TERRA: SUPPORTED}
        )
        self.assertEqual(
            rlm.adjudications,
            [],
            "only the highest or disputed findings are adjudicated",
        )
        self.assertNotIn("ensemble", result["blind"] or {})

    def test_helper_bounds_the_batch_and_skips_proven_and_non_lane_findings(
        self,
    ) -> None:
        judge = ensemble_judge
        high = {
            "level": "high",
            "source": "deep:core-opus",
            "host_confirmed": True,
            "file": "a.py",
            "line": 1,
        }
        findings = [dict(high, claim=f"c{n}") for n in range(judge.MAX_ADJUDICATED + 3)]
        findings += [
            dict(high, source="ensemble:quint"),
            dict(high, test_run=1),
            dict(high, level="low", finder_level="low"),
        ]
        calls: list[Any] = []

        class Frames:
            async def run(
                self, phase: str, jobs: list[Any], **options: Any
            ) -> list[Any]:
                calls.append((options["model"], len(jobs)))
                return [SUPPORTED for _ in jobs]

        out = asyncio.run(
            judge.adjudicate(
                Frames(),
                findings,
                {"core-opus": OPUS},
                lambda finding: ("3 + for", f"> 3 | {base.LOOP_QUOTE}"),
                thinking=None,
                cutoff=None,
            )
        )
        self.assertEqual(calls, [(TERRA, judge.MAX_ADJUDICATED)])
        self.assertEqual(out["asked"], judge.MAX_ADJUDICATED)
        self.assertEqual(
            sum("blind" in item for item in findings), judge.MAX_ADJUDICATED
        )
        asked = [item for item in findings if "blind" in item]
        self.assertEqual(
            [item["claim"] for item in asked],
            [f"c{n}" for n in range(judge.MAX_ADJUDICATED)],
        )
        left = [
            item
            for item in findings[judge.MAX_ADJUDICATED : judge.MAX_ADJUDICATED + 3]
            if "blind" not in item
        ]
        self.assertEqual(
            len(left), 3, "the findings beyond the cap stay in the list, unmarked"
        )
        self.assertEqual(
            len(findings),
            judge.MAX_ADJUDICATED + 3 + 3,
            "adjudication never removes a finding",
        )
        self.assertIn("3 more stay unproved", " ".join(out["notes"]))

    def test_each_reply_is_checked_against_the_code_shown_for_its_own_finding(
        self,
    ) -> None:
        first = {
            "level": "high",
            "source": "deep:core-opus",
            "host_confirmed": True,
            "file": "a.py",
            "line": 1,
            "claim": "first",
        }
        second = dict(first, file="b.py", line=2, claim="second")
        code = {
            "a.py": ("1 + alpha()", "> 1 | alpha()"),
            "b.py": ("2 + beta()", "> 2 | beta()"),
        }
        replies = [
            {"verdict": "supported", "evidence": "beta()"},
            {"verdict": "refuted", "evidence": "beta()"},
            {"verdict": "supported", "evidence": "alpha()"},
            {"verdict": "supported", "evidence": "beta()"},
        ]

        class Frames:
            async def run(
                self, phase: str, jobs: list[Any], **options: Any
            ) -> list[Any]:
                return replies[:2] if len(jobs) == 2 else []

        out = asyncio.run(
            ensemble_judge.adjudicate(
                Frames(),
                [first, second],
                {"core-opus": OPUS},
                lambda finding: code[finding["file"]],
                thinking=None,
                cutoff=None,
            )
        )
        self.assertNotIn(
            "blind",
            first,
            "a quote of the other finding's code proves nothing for this one",
        )
        self.assertEqual(second["blind"], "refuted")
        self.assertEqual((out["asked"], out["refuted"], out["supported"]), (1, 1, 0))
        self.assertTrue(any("1 finding" in note for note in out["notes"]), out["notes"])


if __name__ == "__main__":
    unittest.main()
