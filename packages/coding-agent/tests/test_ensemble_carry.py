from __future__ import annotations

import asyncio
import importlib
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

deep_repo = importlib.import_module("autoreview_deep_repo")
infer_api = importlib.import_module("infer_api")
investigate_module = importlib.import_module("autoreview_deep_investigate")

CALC = """def total(items):
    s = 0
    for i in range(len(items) - 1):
        s += items[i]["price"]
    return s


def average(items, count):
    if count < 0:
        return 0
    return total(items) / count
"""
LOOP_QUOTE = "for i in range(len(items) - 1):"
GUARD_QUOTE = "if count < 0:"
READ_ALL = {"read": {"path": "calc.py", "start": 1, "end": 11}}
READ_HEAD = {"read": {"path": "calc.py", "start": 1, "end": 5}}
FIRST_ID = 1
VIEW_BOUND = 7_000
OWED_SHAPE = {
    "id": "S1",
    "name": "registry-member",
    "text": "Check each registry sibling.",
}


def _git(cwd: str, *args: str) -> None:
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
    subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True)


def _finding(line: int, claim: str, quote: str = LOOP_QUOTE) -> dict[str, Any]:
    return {
        "file": "calc.py",
        "line": line,
        "severity": "high",
        "category": "correctness",
        "claim": claim,
        "why": claim,
        "scenario": "total([{'price': 1}, {'price': 2}]) returns 1; it should return 3.",
        "confidence": 0.9,
        "evidence": [{"path": "calc.py", "line": line, "quote": quote}],
    }


OFF_BY_ONE = _finding(
    3, "total() skips the last item because the loop stops one index short."
)
SAME_LINE_OTHER = _finding(
    3, "The loop bound is recomputed from len(items) on every pass."
)
ZERO_DIVIDE = _finding(
    9, "average() divides by zero for count 0; the guard tests count < 0.", GUARD_QUOTE
)


def _reply(
    findings: list[dict[str, Any]],
    requests: list[Any],
    done: bool = False,
    **extra: Any,
) -> dict[str, Any]:
    return {
        "findings": findings,
        "requests": requests,
        "checked": [],
        "done": done,
        **extra,
    }


def _cite(path: str, line: int, quote: str) -> dict[str, Any]:
    return {"path": path, "line": line, "quote": quote}


def _head(root: str) -> str:
    args = ["git", "rev-parse", "HEAD"]
    return subprocess.run(
        args, cwd=root, capture_output=True, text=True, check=True
    ).stdout.strip()


def _withdraw(
    lead: Any, why: str = "the bound is intentional", evidence: Any = None
) -> dict[str, Any]:
    cited = [_cite("calc.py", 3, LOOP_QUOTE)] if evidence is None else evidence
    return {"lead": lead, "why": why, "evidence": cited}


class ScriptedFrames:
    """The `FramesRunner` surface `investigate` uses: one scripted reply per call, in order."""

    def __init__(self, replies: list[Any]) -> None:
        self.replies = replies
        self.views: list[list[str]] = []
        self.timings: list[dict[str, Any]] = []

    async def run(
        self,
        phase: str,
        jobs: list[Any],
        *,
        contract: Any,
        model: Any,
        thinking: Any,
        cutoff: Any = None,
        context: Any = None,
        session_id: Any = None,
    ) -> list[Any]:
        ((_label, _task, views),) = jobs
        self.views.append(list(views))
        return [self.replies[len(self.views) - 1]]

    def joined(self, call: int) -> str:
        return "\n".join(self.views[call])


class CarryTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        root = self._tmp.name
        _git(root, "init", "-q", "-b", "main")
        Path(root, "calc.py").write_text(CALC)
        _git(root, "add", ".")
        _git(root, "commit", "-qm", "head")
        self.repo = deep_repo.Repo(root, _head(root))

    def investigate(
        self,
        replies: list[Any],
        *,
        ensemble: bool = True,
        lens: str = "core-opus",
        repo: Any = None,
        shapes: Any = None,
    ) -> tuple[dict[str, Any], ScriptedFrames]:
        frames = ScriptedFrames(replies)
        kwargs: dict[str, Any] = {"ensemble": ensemble} if ensemble else {}
        outcome = asyncio.run(
            investigate_module.investigate(
                frames,
                lens,
                ["Title: calc fixes"],
                repo or self.repo,
                rounds=len(replies),
                model=None,
                thinking=None,
                cutoff=None,
                clock=time.monotonic,
                something_outside=False,
                shapes=shapes,
                task_override="Review the change.",
                **kwargs,
            )
        )
        return outcome, frames

    def claims(self, outcome: dict[str, Any]) -> list[str]:
        return [item["claim"] for item in outcome["reply"]["findings"]]


class CarryAcrossRoundsTest(CarryTestCase):
    def test_omitted_candidate_is_kept(self) -> None:
        outcome, frames = self.investigate(
            [_reply([OFF_BY_ONE], [READ_ALL]), _reply([], [], done=True)]
        )
        self.assertEqual(self.claims(outcome), [OFF_BY_ONE["claim"]])
        second = frames.joined(1)
        self.assertIn(
            f"[{FIRST_ID}] calc.py:3", second, "the next view names the candidate by id"
        )
        self.assertIn(OFF_BY_ONE["claim"], second)
        self.assertIn(
            "read calc.py:1-11",
            second,
            "the previous round's result text stays in the next view",
        )
        self.assertEqual(outcome["record"]["candidates"], 1)
        self.assertEqual(outcome["record"]["withdrawn"], [])

    def test_non_ensemble_is_unchanged(self) -> None:
        outcome, frames = self.investigate(
            [_reply([OFF_BY_ONE], [READ_ALL]), _reply([], [], done=True)],
            ensemble=False,
        )
        self.assertEqual(outcome["reply"]["findings"], [])
        self.assertNotIn(OFF_BY_ONE["claim"], frames.joined(1))
        self.assertNotIn("candidates", outcome["record"])
        self.assertNotIn("withdrawn", outcome["record"])

    def test_restatement_not_duplicated(self) -> None:
        restated = dict(
            OFF_BY_ONE, claim=OFF_BY_ONE["claim"].replace(" the ", "  the  ")
        )
        outcome, frames = self.investigate(
            [
                _reply([OFF_BY_ONE], [READ_ALL]),
                _reply([restated, SAME_LINE_OTHER], [READ_HEAD]),
                _reply([OFF_BY_ONE], [], done=True),
            ]
        )
        self.assertEqual(
            self.claims(outcome), [OFF_BY_ONE["claim"], SAME_LINE_OTHER["claim"]]
        )
        third = frames.joined(2)
        self.assertIn(f"[{FIRST_ID}] calc.py:3 {OFF_BY_ONE['claim']}", third)
        self.assertIn(f"[{FIRST_ID + 1}] calc.py:3 {SAME_LINE_OTHER['claim']}", third)
        self.assertNotIn(
            f"[{FIRST_ID + 2}]", third, "an exact restatement must not mint a new id"
        )

    def test_candidates_accumulate(self) -> None:
        outcome, _ = self.investigate(
            [
                _reply([OFF_BY_ONE], [READ_ALL]),
                _reply([ZERO_DIVIDE], [READ_HEAD]),
                _reply([], [], done=True),
            ]
        )
        self.assertEqual(
            self.claims(outcome), [OFF_BY_ONE["claim"], ZERO_DIVIDE["claim"]]
        )

    def test_recall_index_still_works(self) -> None:
        outcome, frames = self.investigate(
            [
                _reply([OFF_BY_ONE], [READ_ALL]),
                _reply([], [READ_HEAD]),
                _reply([], [{"recall": {"id": "r1.1"}}]),
                _reply([], [], done=True),
            ]
        )
        fourth = frames.joined(3)
        self.assertIn("## recalled r1.1", fourth)
        self.assertIn(
            "r1.1: ", frames.joined(2), "the earlier-results index still lists r1.1"
        )
        self.assertIn(OFF_BY_ONE["claim"], fourth)
        self.assertEqual(self.claims(outcome), [OFF_BY_ONE["claim"]])

    def test_view_is_bounded_ledger_keeps_all(self) -> None:
        many = [_finding(3, f"candidate {n} " + "word " * 80) for n in range(40)]
        replies = [
            _reply(many[start : start + 8], [READ_HEAD]) for start in range(0, 40, 8)
        ]
        outcome, frames = self.investigate([*replies, _reply([], [], done=True)])
        self.assertEqual(len(outcome["reply"]["findings"]), 40)
        shown = [view for view in frames.views[-1] if "kept by the host" in view]
        self.assertEqual(len(shown), 1)
        self.assertLessEqual(len(shown[0]), VIEW_BOUND)
        self.assertIn("not shown", shown[0])


class CarryResultTextTest(CarryTestCase):
    def sent_back(self, ensemble: bool, repo: Any = None) -> ScriptedFrames:
        _, frames = self.investigate(
            [
                _reply([], [READ_ALL]),
                _reply([], []),
                _reply([], [], done=True, checked=["S1"]),
            ],
            ensemble=ensemble,
            repo=repo,
            shapes=[OWED_SHAPE],
        )
        return frames

    def test_toolless_round_keeps_last_result(self) -> None:
        frames = self.sent_back(ensemble=True)
        self.assertIn("## [r1.1] read calc.py:1-11", frames.joined(2))
        self.assertIn(
            "def average(items, count):",
            frames.joined(2),
            "the body, not only the index line",
        )

    def test_plain_round_drops_result(self) -> None:
        frames = self.sent_back(ensemble=False)
        self.assertNotIn("## [r1.1]", frames.joined(2))
        self.assertIn(
            "r1.1: read calc.py:1-11",
            frames.joined(2),
            "only the one-line index remains",
        )

    def test_carried_result_text_is_bounded(self) -> None:
        rows = (f"value_{n} = {'x' * 90}\n" for n in range(2_000))
        Path(self._tmp.name, "big.py").write_text("".join(rows))
        _git(self._tmp.name, "add", ".")
        _git(self._tmp.name, "commit", "-qm", "big")
        big = deep_repo.Repo(self._tmp.name, _head(self._tmp.name))
        _, frames = self.investigate(
            [
                _reply([], [{"read": {"path": "big.py", "start": 1, "end": 2_000}}]),
                _reply([], []),
                _reply([], [], done=True, checked=["S1"]),
            ],
            repo=big,
            shapes=[OWED_SHAPE],
        )
        served = [
            view for view in frames.views[1] if "Results of your requests" in view
        ]
        carried = [
            view for view in frames.views[2] if "Results of your requests" in view
        ]
        self.assertEqual(len(served), 1)
        self.assertGreater(
            len(served[0]), 13_000, "the served result exceeds the bound"
        )
        self.assertEqual(len(carried), 1)
        self.assertLessEqual(len(carried[0]), 13_000)


class CitedWithdrawalTest(CarryTestCase):
    def test_cited_withdrawal(self) -> None:
        outcome, frames = self.investigate(
            [
                _reply([OFF_BY_ONE, ZERO_DIVIDE], [READ_ALL]),
                _reply([], [READ_HEAD], refuted=[_withdraw(FIRST_ID)]),
                _reply([], [], done=True),
            ]
        )
        self.assertEqual(self.claims(outcome), [ZERO_DIVIDE["claim"]])
        self.assertNotIn(
            OFF_BY_ONE["claim"],
            frames.joined(2),
            "a withdrawn candidate leaves the next view",
        )
        self.assertEqual(outcome["record"]["withdrawn"], [FIRST_ID])

    def test_withdrawal_listed_once(self) -> None:
        outcome, _ = self.investigate(
            [
                _reply([OFF_BY_ONE, ZERO_DIVIDE], [READ_ALL]),
                _reply(
                    [],
                    [READ_HEAD],
                    refuted=[_withdraw(FIRST_ID), _withdraw(FIRST_ID)],
                ),
                _reply([], [], done=True),
            ]
        )
        self.assertEqual(self.claims(outcome), [ZERO_DIVIDE["claim"]])
        self.assertEqual(
            outcome["record"]["withdrawn"],
            [FIRST_ID],
            "one lead refuted twice in a reply is recorded once",
        )

    def test_invalid_withdrawal(self) -> None:
        bad_updates: list[Any] = [
            [_withdraw(FIRST_ID, why="")],
            [_withdraw(FIRST_ID, why="   ")],
            [_withdraw(FIRST_ID, evidence=[])],
            [
                _withdraw(
                    FIRST_ID, evidence=[_cite("calc.py", 3, "this text is not there")]
                )
            ],
            [
                _withdraw(
                    FIRST_ID, evidence=[_cite("missing.py", 1, "def total(items):")]
                )
            ],
            [_withdraw(FIRST_ID, evidence="calc.py:3")],
            [_withdraw(str(FIRST_ID))],
            [_withdraw(True)],
            [_withdraw([FIRST_ID])],
            [_withdraw({"id": FIRST_ID})],
            [_withdraw(None)],
            [_withdraw(FIRST_ID + 50)],
            ["not a withdrawal", 7, None],
            {"lead": FIRST_ID},
        ]
        for update in bad_updates:
            with self.subTest(update=update):
                outcome, _ = self.investigate(
                    [
                        _reply([OFF_BY_ONE], [READ_ALL]),
                        _reply([], [READ_HEAD], refuted=update),
                        _reply([], [], done=True),
                    ]
                )
                self.assertEqual(self.claims(outcome), [OFF_BY_ONE["claim"]])
                self.assertEqual(outcome["record"]["withdrawn"], [])

    def test_malformed_update_keeps_candidate(self) -> None:
        outcome, _ = self.investigate(
            [
                _reply([OFF_BY_ONE], [READ_ALL]),
                {"findings": "none", "requests": [READ_HEAD], "done": False},
                _reply([], [], done=True),
            ]
        )
        self.assertEqual(self.claims(outcome), [OFF_BY_ONE["claim"]])

    def test_replay_is_deterministic(self) -> None:
        script = [
            _reply([OFF_BY_ONE, SAME_LINE_OTHER], [READ_ALL]),
            _reply([OFF_BY_ONE], [READ_HEAD], refuted=[_withdraw(FIRST_ID)]),
            _reply([], [READ_HEAD], refuted=[_withdraw(FIRST_ID)]),
            _reply([], [], done=True),
        ]
        first, first_frames = self.investigate(script)
        second, second_frames = self.investigate(script)
        self.assertEqual(first_frames.views, second_frames.views)
        self.assertEqual(first["reply"], second["reply"])
        self.assertEqual(
            self.claims(first),
            [SAME_LINE_OTHER["claim"]],
            "a withdrawn candidate stays withdrawn when a later round restates it",
        )
        self.assertEqual(
            first["record"]["withdrawn"], [FIRST_ID], "a replayed withdrawal is a no-op"
        )


class CarryIdentityTest(CarryTestCase):
    def commit_files(self, **files: str) -> Any:
        for name, text in files.items():
            Path(self._tmp.name, name).parent.mkdir(parents=True, exist_ok=True)
            Path(self._tmp.name, name).write_text(text)
        _git(self._tmp.name, "add", ".")
        _git(self._tmp.name, "commit", "-qm", "more")
        return deep_repo.Repo(self._tmp.name, _head(self._tmp.name))

    def test_long_paths_stay_distinct(
        self,
    ) -> None:
        stem = "src/" + "a" * 200
        repo = self.commit_files(**{stem + "A.py": CALC, stem + "B.py": CALC})
        pair = [
            dict(
                OFF_BY_ONE,
                file=stem + suffix,
                evidence=[_cite(stem + suffix, 3, LOOP_QUOTE)],
            )
            for suffix in ("A.py", "B.py")
        ]
        outcome, _ = self.investigate(
            [_reply(pair, [READ_ALL]), _reply([], [], done=True)], repo=repo
        )
        self.assertEqual(
            [item["file"] for item in outcome["reply"]["findings"]],
            [stem + "A.py", stem + "B.py"],
        )

    def test_long_claims_stay_distinct(
        self,
    ) -> None:
        shared = "the loop stops one index short " * 80
        pair = [_finding(3, f"{shared}{tail}") for tail in ("first", "second")]
        outcome, _ = self.investigate(
            [_reply(pair, [READ_ALL]), _reply([], [], done=True)]
        )
        self.assertEqual(len(outcome["reply"]["findings"]), 2)

    def candidates_from(self, *findings: dict[str, Any]) -> dict[str, Any]:
        reply = [_reply(list(findings), [READ_ALL]), _reply([], [], done=True)]
        return self.investigate(reply)[0]

    def test_bad_locations_refused(self) -> None:
        bad = [
            {"file": "missing.py"},
            {"file": None},
            {"file": ""},
            {"file": 7},
            {"file": "../calc.py"},
            {"line": 0},
            {"line": 999},
            {"line": -1},
            {"line": "x"},
            {"line": True},
            {"line": 3.5},
            {"line": None},
            {"line": [3]},
        ]
        for patch in bad:
            with self.subTest(patch=patch):
                outcome = self.candidates_from(dict(OFF_BY_ONE, **patch))
                self.assertEqual(outcome["reply"]["findings"], [])
                self.assertEqual(outcome["record"]["candidates"], 0)

    def test_spelling_variants_merge(self) -> None:
        for spelling in (
            {"file": "./calc.py"},
            {"line": "3"},
            {"file": " calc.py ", "line": 3},
        ):
            with self.subTest(spelling=spelling):
                outcome = self.candidates_from(OFF_BY_ONE, dict(OFF_BY_ONE, **spelling))
                self.assertEqual(outcome["record"]["candidates"], 1)


class CarryEvidenceTest(CarryTestCase):
    BAD_QUOTE = [_cite("calc.py", 3, "this text is not there")]

    def test_valid_quote_replaces_invalid(self) -> None:
        broken = dict(OFF_BY_ONE, evidence=self.BAD_QUOTE)
        outcome, _ = self.investigate(
            [_reply([broken], [READ_ALL]), _reply([OFF_BY_ONE], [], done=True)]
        )
        (kept,) = outcome["reply"]["findings"]
        self.assertEqual(kept["evidence"], OFF_BY_ONE["evidence"])
        self.assertEqual(outcome["record"]["candidates"], 1)

    def test_invalid_quote_keeps_valid(self) -> None:
        broken = dict(OFF_BY_ONE, evidence=self.BAD_QUOTE)
        outcome, _ = self.investigate(
            [_reply([OFF_BY_ONE], [READ_ALL]), _reply([broken], [], done=True)]
        )
        (kept,) = outcome["reply"]["findings"]
        self.assertEqual(kept["evidence"], OFF_BY_ONE["evidence"])

    def test_valid_restatement_keeps_first(self) -> None:
        other = dict(
            OFF_BY_ONE, evidence=[_cite("calc.py", 4, 's += items[i]["price"]')]
        )
        outcome, _ = self.investigate(
            [_reply([OFF_BY_ONE], [READ_ALL]), _reply([other], [], done=True)]
        )
        self.assertEqual(outcome["reply"]["findings"], [OFF_BY_ONE])

    def test_withdrawn_stays_withdrawn(
        self,
    ) -> None:
        broken = dict(OFF_BY_ONE, evidence=self.BAD_QUOTE)
        outcome, _ = self.investigate(
            [
                _reply([broken], [READ_ALL]),
                _reply([], [READ_HEAD], refuted=[_withdraw(FIRST_ID)]),
                _reply([OFF_BY_ONE], [], done=True),
            ]
        )
        self.assertEqual(outcome["reply"]["findings"], [])
        self.assertEqual(outcome["record"]["withdrawn"], [FIRST_ID])


class CarryScopeTest(CarryTestCase):
    def test_failed_attempt_gets_no_carry(self) -> None:
        outcome, _ = self.investigate(
            [
                _reply([OFF_BY_ONE], [READ_ALL]),
                _reply([ZERO_DIVIDE], [READ_HEAD]),
                infer_api.Incomplete({"reason": "contract"}),
            ]
        )
        self.assertEqual(outcome["record"]["status"], "failed")
        self.assertEqual(self.claims(outcome), [ZERO_DIVIDE["claim"]])
        self.assertNotIn("candidates", outcome["record"])

    def test_ledger_is_per_investigation(self) -> None:
        first, _ = self.investigate(
            [_reply([OFF_BY_ONE], [READ_ALL]), _reply([], [], done=True)]
        )
        script = [_reply([], [READ_HEAD]), _reply([], [], done=True)]
        other, frames = self.investigate(script, lens="ops-haiku")
        self.assertEqual(self.claims(first), [OFF_BY_ONE["claim"]])
        self.assertEqual(self.claims(other), [])
        self.assertNotIn(
            OFF_BY_ONE["claim"], "\n".join(frames.joined(call) for call in range(2))
        )
        self.assertEqual(other["record"]["candidates"], 0)

    def test_empty_ledger_adds_no_view(self) -> None:
        _, frames = self.investigate(
            [_reply([], [READ_ALL]), _reply([], [], done=True)]
        )
        self.assertNotIn("kept by the host", frames.joined(1))

    def test_checked_notes_persist_across_rounds_without_duplicating(self) -> None:
        _, frames = self.investigate(
            [
                _reply([], [READ_ALL], checked=["calc.py:1 average handles empty"]),
                _reply([], [READ_HEAD], checked=["calc.py:1 average handles empty", "calc.py:4 total sums prices"]),
                _reply([], [], done=True),
            ]
        )
        self.assertIn("calc.py:1 average handles empty", frames.joined(1))
        self.assertEqual(frames.joined(2).count("calc.py:1 average handles empty"), 1)
        self.assertIn("calc.py:4 total sums prices", frames.joined(2))


if __name__ == "__main__":
    unittest.main()
