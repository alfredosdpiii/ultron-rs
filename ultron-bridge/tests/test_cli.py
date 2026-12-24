import json
import subprocess
import sys
from datetime import UTC, datetime
from pathlib import Path

import pytest
from support import PRIVATE_CHAT, principal

from core.access import conversation_code
from core.dispatch import request_task
from core.observe import observe
from core.store import Store

BRIDGE = Path(__file__).parent.parent / "bridge.py"


@pytest.fixture
def bridge(tmp_path):
    state = tmp_path / "state"

    def run(*arguments: str, expect: int = 0) -> str:
        command = [sys.executable, str(BRIDGE), "--state-dir", str(state), *arguments]
        done = subprocess.run(command, capture_output=True, text=True, timeout=30, check=False)
        assert done.returncode == expect, done.stderr
        return done.stdout + done.stderr

    run.state = state
    return run


def field(output: str, name: str) -> str:
    return next(
        line.split(": ", 1)[1] for line in output.splitlines() if line.startswith(f"{name}: ")
    )


def test_commands_from_publish_to_revoke(bridge, desk, tmp_path):
    draft = tmp_path / "draft.json"
    draft.write_text(json.dumps(desk.draft()))
    shown = bridge("publish", str(draft))
    assert "Keep the breadth-first solver" in shown
    bridge("publish", str(draft), "--approve", "0" * 64, expect=1)
    bridge("publish", str(draft), "--approve", field(shown, "digest"))

    pairing = conversation_code(PRIVATE_CHAT)
    scope = [
        "--subject",
        "bryan-subject",
        "--source",
        "desk-a",
        "--conversation",
        pairing,
        "--days",
        "1",
    ]
    bridge("grant", "grok", "minotaur", *scope, "--action", "observe", "--action", "fork")

    store = Store.open(bridge.state)
    now = datetime.now(UTC)
    assert observe(store, principal(), "minotaur", None, now).status == "current"

    receipt_id = request_task(
        store, principal(), "fork", "minotaur", "desk-a", 1, "request-0001", now
    ).receipt_id
    listed = bridge("tasks")
    assert receipt_id in listed and "pending" in listed
    bridge("deny", receipt_id)
    assert store.receipt(receipt_id).state == "denied"

    bridge("revoke", "grok", "minotaur")
    assert observe(store, principal(), "minotaur", None, now).status == "example"
    bridge("revoke", "grok", "minotaur", expect=1)


def test_refusal_hides_the_secret(bridge, desk, tmp_path):
    secret = "ghp_" + "a1B2" * 9
    draft = tmp_path / "draft.json"
    draft.write_text(json.dumps(desk.draft(decision=secret)))
    assert secret not in bridge("publish", str(draft), expect=1)
