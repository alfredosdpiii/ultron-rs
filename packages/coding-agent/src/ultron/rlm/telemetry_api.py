"""`telemetry`: this machine's stored Ultron sessions projected into a SQLite store (`<agent_dir>/telemetry.sqlite`)
by the Rust host, and queried for repeated manual work, tool friction, timelines, cost and frozen scopes.
"""

from __future__ import annotations

import os
from typing import Any

Cwd = str | os.PathLike[str] | None


def _cwd(cwd: Cwd) -> str | None:
    if cwd is None:
        return None
    if cwd == "all":
        return "all"
    path = os.fspath(cwd)
    if not path:
        raise ValueError('telemetry cwd must be a path or "all"')
    return os.path.abspath(path)


def _payload(**fields: Any) -> dict[str, Any]:
    return {key: value for key, value in fields.items() if value is not None}


class Telemetry:
    """Agent telemetry over your stored sessions. Every call is awaited. Queries sync new and changed session files
    into the store first (`sync=False` skips that) and default to this project's sessions (`cwd=` another path, or
    "all"); `days=` keeps the last n days, `scope=` pins a query to a frozen scope.

    - `await telemetry.summary()`: `{sessions, actions, rlm_ops, errors, pending, total_tokens, total_cost,
      top_tools: [{tool_name, count, error_count}]}`.
    - `await telemetry.patterns(min_count=3)`: repeated commands, `[{tool_name, normalized_command, count,
      error_count, avg_duration_ms, example_command, example_span}]`, most frequent first: candidates for a code
      skill or a CLI subcommand.
    - `await telemetry.actions(failed=True, tool="bash")`: tool calls and the operations an `rlm` cell ran
      (`kind="rlm_op"`), `[{id, session_id, seq, parent_action_id, kind, tool_name, command, normalized_command,
      input_preview, output_preview, status, exit_code, error_text, duration_ms, started_at, span}]`.
    - `await telemetry.timeline(session_id)`, `await telemetry.action(id)`, `await telemetry.sessions()`,
      `await telemetry.cost(by="model")`.
    - `await telemetry.scope_freeze("before-fix")` freezes what is stored now; a query with `scope="before-fix"`
      gives the same answer after later work. `scope_list()`, `scope_show(name)`, `scope_delete(name)`.

    An action's `span` (`session://<id>#<entry>`) is readable with `sessions.read`."""

    def __init__(self, bridge: Any) -> None:
        self._bridge = bridge

    async def sync(self, *, cwd: Cwd = None, days: float | None = None) -> dict[str, Any]:
        """Projects new and changed session files of this project (`cwd=` another path, or "all"), modified in the
        last `days` days if given: `{scanned, ingested, skipped, errors}`."""
        return await self._bridge.request("telemetry.sync", _payload(cwd=_cwd(cwd), days=days))

    async def summary(self, *, cwd: Cwd = None, days: float | None = None, scope: str | None = None,
                      sync: bool | None = None) -> dict[str, Any]:
        """Session, action, error and token totals with the most used tools."""
        return await self._bridge.request("telemetry.summary", _payload(
            cwd=_cwd(cwd), days=days, scope=scope, sync=sync))

    async def sessions(self, *, cwd: Cwd = None, days: float | None = None, scope: str | None = None,
                       limit: int | None = None, sync: bool | None = None) -> list[dict]:
        """Sessions newest first, at most `limit` (default 50), with their model, tokens, cost, action and error
        counts."""
        reply = await self._bridge.request("telemetry.sessions", _payload(
            cwd=_cwd(cwd), days=days, scope=scope, limit=limit, sync=sync))
        return reply["sessions"]

    async def actions(self, *, cwd: Cwd = None, days: float | None = None, scope: str | None = None,
                      search: str | None = None, tool: str | None = None, kind: str | None = None,
                      status: str | None = None, failed: bool | None = None, session_id: str | None = None,
                      limit: int | None = None, sync: bool | None = None) -> list[dict]:
        """Actions newest first, at most `limit` (default 50): `search` is a substring of the command, input or
        output; `kind` is "tool" or "rlm_op"; `status` is "ok", "error" or "pending"; `failed=True` keeps errors."""
        reply = await self._bridge.request("telemetry.actions", _payload(
            cwd=_cwd(cwd), days=days, scope=scope, search=search, tool=tool, kind=kind, status=status,
            failed=failed, session_id=session_id, limit=limit, sync=sync))
        return reply["actions"]

    async def action(self, id: str, *, sync: bool | None = None) -> dict | None:
        """One action by id (`<session>:<tool call>`), or None."""
        reply = await self._bridge.request("telemetry.action", _payload(id=id, sync=sync))
        return reply["action"]

    async def timeline(self, session_id: str, *, limit: int | None = None, sync: bool | None = None) -> list[dict]:
        """One session's actions in order, at most `limit` (default 200)."""
        reply = await self._bridge.request("telemetry.timeline", _payload(
            session_id=session_id, limit=limit, sync=sync))
        return reply["actions"]

    async def patterns(self, *, cwd: Cwd = None, days: float | None = None, scope: str | None = None,
                       tool: str | None = None, kind: str | None = None, min_count: int | None = None,
                       limit: int | None = None, sync: bool | None = None) -> list[dict]:
        """Commands repeated at least `min_count` times (default 2), grouped with hashes, ids, paths and numbers
        normalized, most frequent first, at most `limit` (default 50)."""
        reply = await self._bridge.request("telemetry.patterns", _payload(
            cwd=_cwd(cwd), days=days, scope=scope, tool=tool, kind=kind, min_count=min_count, limit=limit,
            sync=sync))
        return reply["patterns"]

    async def cost(self, *, cwd: Cwd = None, days: float | None = None, scope: str | None = None,
                   by: str | None = None, sync: bool | None = None) -> dict[str, Any]:
        """Tokens and cost grouped `by` "model" (default) or "session": `{group_by, rows: [{key, messages,
        total_tokens, total_cost}], total_tokens, total_cost}`."""
        return await self._bridge.request("telemetry.cost", _payload(
            cwd=_cwd(cwd), days=days, scope=scope, by=by, sync=sync))

    async def scope_freeze(self, name: str, *, cwd: Cwd = None, sync: bool | None = None) -> dict[str, Any]:
        """Freezes the sessions stored now (this project's, `cwd=` another path, or "all") as scope `name`:
        `{name, created_at, cwd, session_ids, max_seq}`. A name freezes once until deleted."""
        return await self._bridge.request("telemetry.scope_freeze", _payload(name=name, cwd=_cwd(cwd), sync=sync))

    async def scope_list(self) -> list[dict]:
        """Frozen scopes, newest first."""
        reply = await self._bridge.request("telemetry.scope_list", {})
        return reply["scopes"]

    async def scope_show(self, name: str) -> dict | None:
        """Scope `name`, or None."""
        reply = await self._bridge.request("telemetry.scope_show", {"name": name})
        return reply["scope"]

    async def scope_delete(self, name: str) -> bool:
        """Deletes scope `name`; whether it existed."""
        reply = await self._bridge.request("telemetry.scope_delete", {"name": name})
        return reply["deleted"]

    def __repr__(self) -> str:
        return ("<telemetry: sync(*, cwd, days), summary(*, cwd, days, scope, sync), sessions(...), "
                "actions(*, search, tool, kind, status, failed, session_id, limit, ...), action(id), "
                "timeline(session_id, *, limit), patterns(*, tool, kind, min_count, limit, ...), cost(*, by, ...), "
                "scope_freeze(name, *, cwd), scope_list(), scope_show(name), scope_delete(name)>")
