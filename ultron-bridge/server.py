"""Serves approved snapshots, or live workstation tools, over MCP on the loopback interface."""

import argparse
import asyncio
import logging
import time
from collections.abc import Callable, Sequence
from datetime import UTC, datetime
from pathlib import Path
from typing import Annotated, Literal

import uvicorn
from mcp.server.mcpserver import Context, MCPServer
from mcp.server.mcpserver.exceptions import ToolError
from mcp_types import ToolAnnotations
from pydantic import Field, PositiveInt
from starlette.applications import Starlette

from core.auth import ClientConfig, ClientTokens, http_app, load_clients, protected_server
from core.dispatch import TaskRefused, TaskView, request_task, task_status
from core.live import LiveWorkstation
from core.observe import Answer, observe
from core.records import RequestId
from core.store import DEFAULT_STATE_DIR, Store

READ_ONLY = ToolAnnotations(read_only_hint=True, open_world_hint=False)
Query = Annotated[str, Field(max_length=100)]

logger = logging.getLogger("ultron_bridge")


def _milliseconds_since(started: float) -> float:
    return (time.perf_counter() - started) * 1000


def _add_observe(server: MCPServer, tokens: ClientTokens, store: Store) -> None:
    @server.tool(annotations=READ_ONLY)
    def observe_workstream(
        project: Query, context: Context, source: Query | None = None
    ) -> Answer:
        """Read the last approved decision, blocker and next step of one of Bryan's projects.

        This is a snapshot, not live status: give its observation time with the answer.
        If the status is clarify, ask which choice is meant.
        If it is example, say that no real data was returned.
        """
        started = time.perf_counter()
        principal = tokens.principal(context)
        answer = observe(store, principal, project, source, datetime.now(UTC))
        elapsed = _milliseconds_since(started)
        logger.info(
            "tool=observe client=%s status=%s ms=%.1f", principal.client, answer.status, elapsed
        )
        return answer


def _add_tasks(server: MCPServer, tokens: ClientTokens, store: Store) -> None:
    def log(tool: str, view: TaskView) -> TaskView:
        logger.info("tool=%s receipt=%s state=%s", tool, view.receipt_id, view.state)
        return view

    @server.tool(name="request_task")
    def ask_for_task(
        action: Literal["fork", "continue"],
        project: Query,
        source: Query,
        revision: PositiveInt,
        request_id: RequestId,
        context: Context,
    ) -> TaskView:
        """Ask Bryan to approve a fork of a desktop session. Nothing runs until he does.

        Use a new request_id for each new request, and the same one to repeat a request.
        """
        principal = tokens.principal(context)
        now = datetime.now(UTC)
        try:
            view = request_task(
                store, principal, action, project, source, revision, request_id, now
            )
        except TaskRefused as refusal:
            raise ToolError(str(refusal)) from refusal
        return log("request_task", view)

    @server.tool(name="task_status", annotations=READ_ONLY)
    def read_task(receipt_id: Query, context: Context) -> TaskView:
        """Read the state of a task requested earlier from this conversation's client."""
        try:
            view = task_status(store, tokens.principal(context), receipt_id, datetime.now(UTC))
        except TaskRefused as refusal:
            raise ToolError(str(refusal)) from refusal
        return log("task_status", view)


def create_app(
    store: Store, clients: Sequence[ClientConfig], allow_tasks: bool = False
) -> Starlette:
    server, tokens = protected_server("ultron-bridge", clients)
    _add_observe(server, tokens, store)
    if allow_tasks:
        _add_tasks(server, tokens, store)
    audience = next(client.audience for client in clients if client.enabled)
    return http_app(server, audience)


def _add_live(server: MCPServer, tokens: ClientTokens, workstation: LiveWorkstation) -> None:
    async def answer(
        context: Context, tool: str, work: Callable[[], dict]
    ) -> dict[str, object]:
        principal = tokens.principal(context)
        logger.info("tool=%s client=%s", tool, principal.client)
        try:
            return await asyncio.to_thread(work)
        except ValueError as error:
            raise ToolError(str(error)) from error

    @server.tool(annotations=READ_ONLY)
    async def observe_workstream(context: Context, project: Query = "") -> dict[str, object]:
        """See what is happening on the workstation right now.

        Returns open terminals, running Ultron instances, recent sessions and recent jobs.
        `project` narrows matching_terminals by directory, title, agent or address; leave it
        empty for everything. A source that failed is named in errors.
        """
        return await answer(context, "observe_workstream", lambda: workstation.observe(project))

    @server.tool(annotations=READ_ONLY)
    async def read_terminal(
        context: Context, address: str, tail_lines: int = 80
    ) -> dict[str, object]:
        """Read the last lines (300 at most) of a terminal listed by observe_workstream."""
        return await answer(
            context, "read_terminal", lambda: workstation.read_terminal(address, tail_lines)
        )

    @server.tool()
    async def ask_ultron(
        context: Context, prompt: str, cwd: str | None = None, wait_seconds: int = 20
    ) -> dict[str, object]:
        """Give Ultron, the coding agent on the workstation, a task to carry out.

        It starts at once in `cwd` (default: the home directory) and can change files and run
        commands. If the status is still running after wait_seconds (25 at most), pass the
        job_id to check_job.
        """
        return await answer(
            context, "ask_ultron", lambda: workstation.start_job(prompt, cwd, wait_seconds)
        )

    @server.tool(annotations=READ_ONLY)
    async def check_job(context: Context, job_id: str | None = None) -> dict[str, object]:
        """Read the state and output of one ask_ultron job, or list the last ten jobs."""
        return await answer(context, "check_job", lambda: workstation.get_job(job_id))


def create_live_app(
    state_dir: Path, clients: Sequence[ClientConfig], *, home: Path | None = None
) -> Starlette:
    server, tokens = protected_server("ultron-bridge", clients)
    _add_live(server, tokens, LiveWorkstation(state_dir, home))
    audience = next(client.audience for client in clients if client.enabled)
    return http_app(server, audience)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--client", type=Path, action="append", required=True, help="a client file; repeatable"
    )
    parser.add_argument("--state-dir", type=Path, default=DEFAULT_STATE_DIR)
    parser.add_argument("--port", type=int, default=8791)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--allow-tasks", action="store_true", help="let clients ask for forks")
    mode.add_argument(
        "--live", action="store_true", help="serve live tools, which can run Ultron"
    )
    options = parser.parse_args()

    logging.basicConfig(level=logging.INFO)
    clients = load_clients(options.client)
    if options.live:
        app = create_live_app(options.state_dir, clients)
    else:
        app = create_app(Store.open(options.state_dir), clients, options.allow_tasks)
    uvicorn.run(app, host="127.0.0.1", port=options.port, access_log=False)


if __name__ == "__main__":
    main()
