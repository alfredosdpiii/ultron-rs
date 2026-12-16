from __future__ import annotations

import asyncio
import importlib
import sys
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

TESTS = Path(__file__).resolve().parent
if str(TESTS) not in sys.path:
    sys.path.insert(0, str(TESTS))

base = importlib.import_module("test_autoreview_ensemble")
deep = importlib.import_module("autoreview_deep")

SHOWN = "calc_test.py: 1 passed"
BLOCK_HEAD = "Tests the host ran for this change"


class _Session:
    limit = 6

    def __init__(self) -> None:
        self.records: list[Any] = []
        self.closed = 0

    def close(self) -> None:
        self.closed += 1


def _started(session: _Session | None) -> dict[str, Any]:
    out = deep.no_tests()
    if session is not None:
        out.update(session=session, mechanism="stub", shown=[SHOWN], env="none")
    return out


def _run(spec_extra: dict[str, Any], start: Any) -> tuple[dict[str, Any], Any]:
    world = base._World()
    lanes = {
        base.OPUS: base._done(),
        base.TERRA: base._done(),
        base.HAIKU: base._done(),
    }
    rlm = base._PipelineRlm(lanes)
    spec = {
        "repoDir": world.root,
        "base": world.base,
        "head": world.head,
        "mode": "ensemble",
        "model": "groq/stub",
        **spec_extra,
    }
    try:
        with mock.patch.object(deep, "start_tests", start):
            return asyncio.run(base.autoreview_api.run(rlm, spec)), rlm
    finally:
        world.close()


class EnsembleRunTestsTest(unittest.TestCase):
    def test_enabled_runs_tests_once(self) -> None:
        session = _Session()
        start = mock.Mock(return_value=_started(session))
        result, rlm = _run({"runTests": True}, start)
        self.assertEqual(
            start.call_count, 1, "runTests must start one test session in ensemble mode"
        )
        self.assertTrue(result["tests"]["enabled"], result["tests"])
        self.assertEqual(result["tests"]["mechanism"], "stub")
        self.assertEqual(session.closed, 1, "the session closes after the run")
        self.assertGreaterEqual(len(rlm.investigator_items), 3)
        for items in rlm.investigator_items:
            self.assertEqual(
                items.count(BLOCK_HEAD), 1, "every lane sees the test results once"
            )
            self.assertIn(SHOWN, items)

    def test_failed_start_still_completes(self) -> None:
        start = mock.Mock(side_effect=RuntimeError("sandbox exploded"))
        result, rlm = _run({"runTests": True}, start)
        self.assertEqual(start.call_count, 1)
        notes = result["notChecked"]
        self.assertTrue(
            any("Sandboxed tests did not run" in note for note in notes), notes
        )
        self.assertTrue(result["complete"], result["incomplete"])
        self.assertFalse(any(BLOCK_HEAD in items for items in rlm.investigator_items))

    def test_unavailable_sandbox_is_noted(self) -> None:
        out = deep.no_tests("tests not run: no sandbox available")
        result, _ = _run({"runTests": True}, mock.Mock(return_value=out))
        self.assertIn("Tests not run: no sandbox available.", result["notChecked"])

    def test_disabled_never_starts_tests(self) -> None:
        start = mock.Mock(return_value=_started(_Session()))
        result, rlm = _run({}, start)
        start.assert_not_called()
        self.assertFalse(result["tests"]["enabled"])
        self.assertFalse(any(BLOCK_HEAD in items for items in rlm.investigator_items))


if __name__ == "__main__":
    unittest.main()
