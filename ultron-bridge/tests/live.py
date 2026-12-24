"""Runs the installed Ultron in an isolated home, with no model and no user session."""

import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path
from uuid import UUID

ULTRON = shutil.which("ultron") or str(Path.home() / ".local/bin/ultron")
UNREACHABLE = {"providers": {"anthropic": {"baseUrl": "http://127.0.0.1:9"}}}


class IsolatedUltron:
    """The directory is short because Ultron keeps Unix sockets, at most 107 bytes, in it."""

    def __init__(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="ub-", dir="/var/tmp")
        root = Path(self.directory.name)
        self.agent, self.work = root / "agent", root / "work"
        for path in (self.agent, self.work, root / "server"):
            path.mkdir()
        (self.agent / "models.json").write_text(json.dumps(UNREACHABLE))
        self.env = {
            "PATH": os.defpath,
            "HOME": str(root),
            "ULTRON_CODING_AGENT_DIR": str(self.agent),
            "ULTRON_SERVER_DIR": str(root / "server"),
            "ULTRON_HINDSIGHT_URL": "off",
            "ULTRON_MEMORANTADO_URL": "off",
            "ULTRON_LSP": "off",
            "ANTHROPIC_API_KEY": "test-key",
        }

    def __enter__(self) -> "IsolatedUltron":
        return self

    def __exit__(self, *_args: object) -> None:
        self.directory.cleanup()

    def new_session(self, name: str) -> UUID:
        rename = {"id": "name", "type": "set_session_name", "name": name}
        commands = [rename, {"id": "state", "type": "get_state"}]
        done = subprocess.run(
            [ULTRON, "--mode", "rpc", "--model", "anthropic/claude-sonnet-4-5"],
            input="".join(json.dumps(command) + "\n" for command in commands),
            env=self.env,
            cwd=self.work,
            capture_output=True,
            text=True,
            timeout=60,
            check=True,
        )
        replies = [json.loads(line) for line in done.stdout.splitlines()]
        state = next(reply for reply in replies if reply.get("id") == "state")
        return UUID(state["data"]["sessionId"])

    def journals(self) -> dict[str, bytes]:
        return {path.name: path.read_bytes() for path in self.agent.rglob("*.jsonl")}
