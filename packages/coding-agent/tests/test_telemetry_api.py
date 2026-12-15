"""`telemetry` of telemetry_api.py against a fake bridge: each method's request name, payload and unwrapped reply."""

from __future__ import annotations

import asyncio
import importlib
import os
import sys
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

telemetry_api = importlib.import_module("telemetry_api")


class FakeBridge:
    def __init__(self, reply: Any) -> None:
        self.reply = reply
        self.requests: list[tuple[str, dict[str, Any]]] = []

    async def request(self, kind: str, payload: dict[str, Any]) -> Any:
        self.requests.append((kind, payload))
        return self.reply


def run(reply: Any, method: str, *args: Any, **kwargs: Any) -> tuple[Any, list[tuple[str, dict[str, Any]]]]:
    bridge = FakeBridge(reply)
    result = asyncio.run(getattr(telemetry_api.Telemetry(bridge), method)(*args, **kwargs))
    return result, bridge.requests


here = os.path.abspath("rel")
CASES = [
    ("sync", (), {"cwd": "rel", "days": 2}, {"scanned": 1},
     "telemetry.sync", {"cwd": here, "days": 2}, {"scanned": 1}),
    ("summary", (), {"cwd": "all", "scope": "s", "sync": False}, {"sessions": 3},
     "telemetry.summary", {"cwd": "all", "scope": "s", "sync": False}, {"sessions": 3}),
    ("sessions", (), {"days": 1.5, "limit": 5}, {"sessions": [{"id": "a"}]},
     "telemetry.sessions", {"days": 1.5, "limit": 5}, [{"id": "a"}]),
    ("actions", (), {"search": "git", "tool": "bash", "kind": "tool", "status": "error", "failed": True,
                     "session_id": "a", "limit": 3, "scope": "s", "sync": True},
     {"actions": [{"id": "a:b1"}]},
     "telemetry.actions", {"search": "git", "tool": "bash", "kind": "tool", "status": "error",
                           "failed": True, "session_id": "a", "limit": 3, "scope": "s", "sync": True},
     [{"id": "a:b1"}]),
    ("action", ("a:b1",), {}, {"action": None}, "telemetry.action", {"id": "a:b1"}, None),
    ("timeline", ("a",), {"limit": 10, "sync": False}, {"actions": []},
     "telemetry.timeline", {"session_id": "a", "limit": 10, "sync": False}, []),
    ("patterns", (), {"tool": "bash", "kind": "rlm_op", "min_count": 3, "limit": 7},
     {"patterns": [{"count": 3}]},
     "telemetry.patterns", {"tool": "bash", "kind": "rlm_op", "min_count": 3, "limit": 7}, [{"count": 3}]),
    ("cost", (), {"by": "session", "days": 7}, {"rows": []},
     "telemetry.cost", {"by": "session", "days": 7}, {"rows": []}),
    ("scope_freeze", ("before",), {"cwd": "all"}, {"name": "before"},
     "telemetry.scope_freeze", {"name": "before", "cwd": "all"}, {"name": "before"}),
    ("scope_list", (), {}, {"scopes": [{"name": "before"}]}, "telemetry.scope_list", {}, [{"name": "before"}]),
    ("scope_show", ("before",), {}, {"scope": {"name": "before"}},
     "telemetry.scope_show", {"name": "before"}, {"name": "before"}),
    ("scope_delete", ("before",), {}, {"deleted": True}, "telemetry.scope_delete", {"name": "before"}, True),
]


class TelemetryApiTests(unittest.TestCase):
    def test_each_method_sends_its_op_and_unwraps_the_reply(self) -> None:
        seen = [(method, *run(reply, method, *args, **kwargs)) for method, args, kwargs, reply, *_ in CASES]
        wanted = [(method, expected, [(kind, payload)]) for method, _, _, _, kind, payload, expected in CASES]
        self.assertEqual(seen, wanted)

    def test_unset_options_are_left_out_of_the_payload(self) -> None:
        _, requests = run({}, "summary")
        self.assertEqual(requests, [("telemetry.summary", {})])

    def test_an_empty_cwd_is_refused_before_any_request(self) -> None:
        bridge = FakeBridge({})
        with self.assertRaisesRegex(ValueError, "telemetry cwd"):
            asyncio.run(telemetry_api.Telemetry(bridge).summary(cwd=""))
        self.assertEqual(bridge.requests, [])


if __name__ == "__main__":
    unittest.main()
