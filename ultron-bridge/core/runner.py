"""Forks desktop sessions with the installed Ultron command."""

import json
import subprocess
from collections.abc import Mapping

from core.dispatch import RunnerError
from core.records import Source

TIMEOUT_SECONDS = 30
NAME_COLUMN = 2


class UltronRunner:
    """The fork gets a name and no prompt, so no model runs and no remote text reaches it."""

    def __init__(self, binary: str, env: Mapping[str, str] | None = None) -> None:
        self.binary = binary
        self.env = env

    def _run(self, source: Source, arguments: list[str], text: str) -> list[str]:
        try:
            done = subprocess.run(
                [self.binary, *arguments],
                input=text,
                env=self.env,
                cwd=source.cwd,
                capture_output=True,
                text=True,
                timeout=TIMEOUT_SECONDS,
                check=True,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise RunnerError("ultron did not finish normally") from error
        return done.stdout.splitlines()

    def fork(self, source: Source, name: str) -> None:
        arguments = ["--mode", "rpc", "--fork", str(source.session_id), "--name", name]
        lines = self._run(
            source, arguments, json.dumps({"id": name, "type": "get_state"}) + "\n"
        )
        try:
            replies = [json.loads(line) for line in lines]
        except ValueError as error:
            raise RunnerError("ultron sent a reply that is not JSON") from error

        state = next((reply.get("data") for reply in replies if reply.get("id") == name), None)
        if (
            not state
            or state["sessionId"] == str(source.session_id)
            or state.get("sessionName") != name
        ):
            raise RunnerError("ultron did not confirm the fork")

    def count(self, source: Source, name: str) -> int:
        """Count sessions with the name. A list without the source session proves nothing."""
        rows = [line.split("\t") for line in self._run(source, ["-r"], "")]
        if not any(row[0] == str(source.session_id) for row in rows):
            raise RunnerError("ultron did not list the source session")
        return sum(1 for row in rows if len(row) > NAME_COLUMN and row[NAME_COLUMN] == name)
