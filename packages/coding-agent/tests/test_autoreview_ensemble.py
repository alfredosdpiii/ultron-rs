from __future__ import annotations

import asyncio
import importlib
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any, Callable

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

autoreview_api = importlib.import_module("autoreview_api")
autoreview_api_rules = importlib.import_module("autoreview_api_rules")
autoreview_deep_repo = importlib.import_module("autoreview_deep_repo")
infer_api = importlib.import_module("infer_api")
review_api = importlib.import_module("review_api")
ensemble = importlib.import_module("autoreview_ensemble")

BASE_CALC = """def total(items):
    s = 0
    for i in range(len(items)):
        s += items[i]["price"]
    return s


def average(items, count):
    if count == 0:
        return 0
    return total(items) / count
"""
HEAD_CALC = BASE_CALC.replace("range(len(items))", "range(len(items) - 1)").replace(
    "if count == 0:", "if count < 0:"
)


def _git(cwd: str, *args: str) -> str:
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": cwd,
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@t",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@t",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1",
    }
    return subprocess.run(
        ["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True
    ).stdout.strip()


class _World:
    def __init__(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        _git(self.root, "init", "-q", "-b", "main")
        Path(self.root, "calc.py").write_text(BASE_CALC)
        _git(self.root, "add", ".")
        _git(self.root, "commit", "-qm", "base")
        self.base = _git(self.root, "rev-parse", "HEAD")
        Path(self.root, "calc.py").write_text(HEAD_CALC)
        _git(self.root, "commit", "-qam", "head")
        self.head = _git(self.root, "rev-parse", "HEAD")
        diff = _git(self.root, "diff", "-U3", self.base, self.head)
        self.files = review_api.parse_diff(diff)
        self.diff_text = diff
        self.range = f"{self.base}..{self.head}"

    def close(self) -> None:
        self._tmp.cleanup()


def _raw(line: int, claim: str, quote: str, category: str = "correctness") -> dict[str, Any]:
    return {
        "file": "calc.py",
        "line": line,
        "severity": "high",
        "category": category,
        "claim": claim,
        "why": claim,
        "scenario": "total([{'price': 1}, {'price': 2}]) returns 1; it should return 3.",
        "suggested_fix": "Fix it.",
        "confidence": 0.9,
        "evidence": [{"path": "calc.py", "line": line, "quote": quote}],
    }


LOOP_QUOTE = "for i in range(len(items) - 1):"
GUARD_QUOTE = "if count < 0:"
OFF_BY_ONE = _raw(3, "total() skips the last item because the loop stops one index short.", LOOP_QUOTE)
OFF_BY_ONE_AGAIN = _raw(3, "The loop in total() stops one index short and skips the last item.", LOOP_QUOTE)
ZERO_DIVIDE = _raw(9, "average() divides by zero when count is 0 because the guard now tests count < 0.", GUARD_QUOTE)
SWEEP_FIND = _raw(4, "total() indexes items by position instead of iterating them, so a generator input raises TypeError.", 's += items[i]["price"]')


def _done(*findings: dict[str, Any]) -> dict[str, Any]:
    return {"findings": list(findings), "requests": [], "checked": [], "done": True}


Reply = Callable[[int, str, list[str]], Any]


class FakeFrames:
    """The `FramesRunner` surface `investigate` uses, scripted per lane label."""

    def __init__(self, script: dict[str, Reply]) -> None:
        self.script = script
        self.calls: list[dict[str, Any]] = []
        self.timings: list[dict[str, Any]] = []
        self.in_flight = 0
        self.peak = 0
        self.all_in = asyncio.Event()

    async def run(self, phase: str, jobs: list[Any], *, contract: Any, model: Any, thinking: Any,
                  cutoff: Any = None, context: Any = None, session_id: Any = None) -> list[Any]:
        (label, task, views), = jobs
        index = sum(1 for call in self.calls if call["label"] == label)
        self.calls.append({"phase": phase, "label": label, "task": task, "views": list(views),
                           "contract": contract, "model": model, "thinking": thinking})
        self.in_flight += 1
        self.peak = max(self.peak, self.in_flight)
        if self.in_flight == 3:
            self.all_in.set()
        if index == 0:
            await asyncio.wait_for(self.all_in.wait(), timeout=2)
        self.in_flight -= 1
        return [self.script[label](index, task, views)]

    def of(self, label: str) -> list[dict[str, Any]]:
        return [call for call in self.calls if call["label"] == label]


def _run(world: _World, frames: FakeFrames, changed_lines: int = 3) -> dict[str, Any]:
    repo = ensemble.open_repo(world.root, world.head, None, world.diff_text)
    lanes = ensemble.build_ensemble_plan(changed_lines, [])
    views = ensemble.base_views(world.diff_text, world.range, ["Title: calc fixes"])
    return asyncio.run(
        ensemble.run_ensemble(frames, repo, lanes, files=world.files, base_views=views,
                              cutoff=None, clock=time.monotonic)
    )


class BuildEnsemblePlanTest(unittest.TestCase):
    def test_defaults_are_strictly_anthropic_and_openai(self) -> None:
        lanes = ensemble.build_ensemble_plan(400, [])
        self.assertEqual(
            [(lane.name, lane.role, lane.model) for lane in lanes],
            [
                ("core-opus", "core", "claude-subscription/claude-opus-5-5"),
                ("core-openai", "core", "cliproxyapi/gpt-6.1-terra"),
                ("ops-haiku", "ops", "claude-subscription/claude-haiku-5-5"),
            ],
        )
        for lane in lanes:
            provider = lane.model.split("/", 1)[0]
            self.assertIn(provider, ("claude-subscription", "cliproxyapi"), f"{lane.name} must stay on Anthropic or OpenAI")
        self.assertEqual([lane.max_rounds for lane in lanes], [10, 10, 8])
        self.assertEqual([lane.sweep for lane in lanes], [True, True, False], "only core lanes run the gap sweep")

    def test_core_opus_thinking_steps_down_above_large_diff_threshold(self) -> None:
        at_limit = ensemble.build_ensemble_plan(ensemble.LARGE_DIFF_LINES, [])
        above = ensemble.build_ensemble_plan(ensemble.LARGE_DIFF_LINES + 1, [])
        self.assertEqual(ensemble.LARGE_DIFF_LINES, 2_500)
        self.assertEqual(at_limit[0].thinking, "high", "<=2500 LOC keeps core-opus on high")
        self.assertEqual(above[0].thinking, "medium", ">2500 LOC must drop core-opus to medium")
        self.assertEqual(
            [lane.thinking for lane in at_limit[1:]], [lane.thinking for lane in above[1:]],
            "only core-opus reacts to the diff size",
        )

    def test_finder_models_override_lane_models_in_turn(self) -> None:
        lanes = ensemble.build_ensemble_plan(10, ["groq/a", "groq/b"])
        self.assertEqual([lane.model for lane in lanes], ["groq/a", "groq/b", "groq/a"])
        self.assertEqual([lane.name for lane in lanes], ["core-opus", "core-openai", "ops-haiku"])


class RunEnsembleTest(unittest.TestCase):
    def setUp(self) -> None:
        self.world = _World()

    def tearDown(self) -> None:
        self.world.close()

    def test_lanes_run_concurrently_with_lookups_contract_range_and_gap_sweep(self) -> None:
        def opus(index: int, task: str, views: list[str]) -> Any:
            if index == 0:
                return {"findings": [], "requests": [{"read": {"path": "calc.py", "start": 1, "end": 11}}], "done": False}
            if index == 1:
                return _done(OFF_BY_ONE)
            return _done(SWEEP_FIND)

        frames = FakeFrames({
            "core-opus": opus,
            "core-openai": lambda index, task, views: _done(ZERO_DIVIDE) if index == 0 else _done(),
            "ops-haiku": lambda index, task, views: _done(),
        })
        out = _run(self.world, frames)

        self.assertEqual(frames.peak, 3, "the three lanes must be in flight together")
        for call in frames.calls:
            self.assertIs(call["contract"], autoreview_deep_repo.DEEP_CONTRACT, f"{call['label']} must use DEEP_CONTRACT")
            self.assertTrue(any(self.world.range in view for view in call["views"]),
                            f"{call['label']} must see the explicit base..head range")
        served = frames.of("core-opus")[1]["views"]
        self.assertTrue(any("Results of your requests, round 1" in view and "read calc.py:1-11" in view for view in served),
                        "lookups are served read-only from the repository by serve_blocks")
        self.assertEqual([c["model"] for c in frames.of("core-openai")][:1], ["cliproxyapi/gpt-6.1-terra"])
        self.assertEqual(frames.of("core-opus")[0]["thinking"], "high")

        for lane, initial_calls in (("core-opus", 2), ("core-openai", 1)):
            calls = frames.of(lane)
            self.assertGreater(len(calls), initial_calls, f"{lane} must run a gap sweep after done")
            self.assertIn("not yet listed", calls[initial_calls]["task"])
        self.assertEqual(len(frames.of("ops-haiku")), 1, "the ops lane runs no gap sweep")

        claims = sorted(item["claim"] for item in out["findings"])
        self.assertEqual(claims, sorted([OFF_BY_ONE["claim"], ZERO_DIVIDE["claim"], SWEEP_FIND["claim"]]))
        self.assertEqual(out["incomplete"], [])
        self.assertEqual([record["lens"] for record in out["lanes"]], ["core-opus", "core-openai", "ops-haiku"])

    def test_distinct_neighbours_survive_and_true_duplicates_merge(self) -> None:
        neighbour = _raw(4, "Prices are read with items[i]['price'], so a missing price key raises KeyError for partial rows.",
                         's += items[i]["price"]')
        frames = FakeFrames({
            "core-opus": lambda index, task, views: _done(OFF_BY_ONE) if index == 0 else _done(),
            "core-openai": lambda index, task, views: _done(neighbour) if index == 0 else _done(),
            "ops-haiku": lambda index, task, views: _done(OFF_BY_ONE_AGAIN),
        })
        out = _run(self.world, frames)
        records: list[dict[str, Any]] = []
        merged = autoreview_api_rules.dedupe_fast(out["findings"], records)
        self.assertEqual(len(merged), 2, "the off-by-one pair merges; the neighbouring KeyError finding survives")
        twin = next(item for item in merged if item["line"] == 3)
        self.assertEqual(sorted(twin["reviewers"]), ["deep:core-opus", "deep:ops-haiku"])
        self.assertEqual(len(records), 1)

    def test_failed_or_invalid_lane_marks_incomplete(self) -> None:
        frames = FakeFrames({
            "core-opus": lambda index, task, views: _done(OFF_BY_ONE),
            "core-openai": lambda index, task, views: infer_api.Incomplete({"reason": "contract"}),
            "ops-haiku": lambda index, task, views: ["not", "an", "object"],
        })
        out = _run(self.world, frames)
        self.assertEqual(len(out["incomplete"]), 1)
        self.assertIn("core-openai", out["incomplete"][0])
        self.assertIn("ops-haiku", out["incomplete"][0])
        self.assertEqual({item["claim"] for item in out["findings"]}, {OFF_BY_ONE["claim"]})


TERRA = "cliproxyapi/gpt-6.1-terra"
OPUS = "claude-subscription/claude-opus-5-5"
SONNET = "claude-subscription/claude-sonnet-5-5"
HAIKU = "claude-subscription/claude-haiku-5-5"
CONFIRMED = {"verdict": "confirmed", "evidence": "for i in range(len(items) - 1): stops one short.",
             "corrected_line": None, "scenario_holds": True, "introduced": "this_change", "severity": "high",
             "severity_reason": "Wrong totals on every input.", "needs": []}


class _PipelineRlm:
    """`rlm.map` for a whole review: investigators by model (a missing model fails its frame), verifiers confirm."""

    def __init__(self, lanes: dict[str, Any]) -> None:
        self.lanes = lanes
        self.models: list[Any] = []
        self.verifier_items: list[str] = []

    async def map(self, tasks: list[str], items: list[Any], **options: Any) -> list[Any]:
        model = str(options.get("model"))
        if "You investigate one pull request" not in tasks[0]:
            self.verifier_items.append(repr(items))
            if "several findings" in tasks[0]:
                return [[dict(CONFIRMED, finding=k + 1) for k in range(len(item) if isinstance(item, list) else 1)]
                        for item in items]
            return [dict(CONFIRMED) for _ in items]
        self.models.append(model)
        reply = self.lanes.get(model)
        return [infer_api.FrameError({"error": f"{model}: quota exhausted"}) if reply is None else reply]


def _review(lanes: dict[str, Any]) -> tuple[dict[str, Any], _PipelineRlm]:
    world = _World()
    try:
        rlm = _PipelineRlm(lanes)
        spec = {"repoDir": world.root, "base": world.base, "head": world.head, "mode": "ensemble",
                "model": "groq/stub"}
        return asyncio.run(autoreview_api.run(rlm, spec)), rlm
    finally:
        world.close()


class EnsembleFallbackTest(unittest.TestCase):
    def test_build_plan_gives_core_lanes_the_claude_fallback_chain(self) -> None:
        lanes = {lane.name: lane for lane in ensemble.build_ensemble_plan(10, [])}
        self.assertEqual(lanes["core-openai"].fallback_models, (SONNET, HAIKU))
        self.assertEqual(lanes["core-opus"].fallback_models, (SONNET, HAIKU))
        self.assertEqual(lanes["ops-haiku"].fallback_models, (), "ops-haiku already runs on the last fallback")
        overridden = ensemble.build_ensemble_plan(10, [SONNET])
        self.assertEqual(overridden[2].fallback_models, (HAIKU,), "a non-Haiku ops lane falls back to Haiku")

    def test_failed_primary_falls_back_to_sonnet_and_completes(self) -> None:
        result, rlm = _review({OPUS: _done(), SONNET: _done(ZERO_DIVIDE), HAIKU: _done()})
        self.assertIn(TERRA, rlm.models, "core-openai must try its primary first")
        self.assertTrue(result["complete"], f"a lane rescued by its fallback must not fail the review: {result['incomplete']}")
        self.assertTrue(
            any("core-openai" in note and TERRA in note and f"fell back to {SONNET}" in note
                for note in result["notChecked"]),
            f"the fallback must be noted in notChecked: {result['notChecked']}",
        )
        self.assertTrue(any("divides by zero" in item for item in rlm.verifier_items),
                        "the fallback model's finding must reach the verifier")
        lane = next(record for record in result["timing"]["investigators"] if record["lens"] == "core-openai")
        self.assertEqual(lane["model"], SONNET, "the lane record names the model that actually ran")

    def test_terra_and_sonnet_fail_then_haiku_completes(self) -> None:
        result, rlm = _review({OPUS: _done(), HAIKU: _done(ZERO_DIVIDE)})
        self.assertTrue(result["complete"], f"Haiku must rescue core-openai: {result['incomplete']}")
        notes = [note for note in result["notChecked"] if "core-openai" in note]
        self.assertTrue(any(f"fell back to {SONNET}" in note for note in notes), notes)
        self.assertTrue(any(SONNET in note and f"fell back to {HAIKU}" in note for note in notes), notes)
        self.assertTrue(any("divides by zero" in item for item in rlm.verifier_items))

    def test_whole_chain_failing_fails_the_review_closed(self) -> None:
        result, rlm = _review({OPUS: _done(OFF_BY_ONE)})
        self.assertEqual(result["mode"], "ensemble")
        self.assertEqual((rlm.models.count(TERRA), rlm.models.count(SONNET)), (1, 1),
                         "core-openai tries its primary and Sonnet once each before Haiku")
        self.assertFalse(result["complete"], "a lane whose every model failed must fail the review closed")
        self.assertTrue(any("core-openai" in note for note in result["incomplete"]))
        self.assertTrue(any("ops-haiku" in note for note in result["incomplete"]))
        self.assertTrue(any("skips the last item" in item for item in rlm.verifier_items),
                        "the core-opus finding must reach the normal verifier stage")
        lanes = [record["lens"] for record in result["timing"]["investigators"]]
        self.assertEqual(lanes, ["core-opus", "core-openai", "ops-haiku"])


if __name__ == "__main__":
    unittest.main()
