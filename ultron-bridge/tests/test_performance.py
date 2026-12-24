"""Checks p95 processing time against the plan's budgets. Run with -s to see the numbers."""

import asyncio
import time
from collections.abc import Callable
from statistics import median

import pytest
from live import ULTRON, IsolatedUltron
from support import CONVERSATION_KEY, PRIVATE_CHAT, RunningServer, connected, principal

from core.dispatch import approve, dispatch, request_task
from core.observe import observe
from core.records import Grant, Snapshot
from core.runner import UltronRunner
from probes.dot_probe import create_probe
from server import create_app


def milliseconds(work: Callable[[], object]) -> float:
    started = time.perf_counter()
    work()
    return (time.perf_counter() - started) * 1000


def p95(samples: list[float]) -> float:
    return sorted(samples)[-(-95 * len(samples) // 100) - 1]


def report(name: str, samples: list[float], budget: float) -> None:
    spread = f"median {median(samples):.2f}, max {max(samples):.2f}"
    print(
        f"\n{name}: n={len(samples)} p95={p95(samples):.2f} ms ({spread}; budget {budget:.0f})"
    )
    assert p95(samples) <= budget


async def timed_calls(
    url: str, token: str, tool: str, arguments: dict, count: int
) -> list[float]:
    samples = []
    meta = {CONVERSATION_KEY: PRIVATE_CHAT}
    async with connected(url, token) as client:
        for _ in range(count):
            started = time.perf_counter()
            result = await client.call_tool(tool, arguments, meta=meta)
            samples.append((time.perf_counter() - started) * 1000)
            assert not result.is_error
    return samples


def test_probe_calls(issuer):
    with RunningServer(create_probe(issuer.client("dot"))) as running:
        calls = timed_calls(running.url, issuer.token("dot"), "bridge_probe", {}, 20)
        report("probe", asyncio.run(calls), 1000)


def test_local_reads(desk, now):
    desk.publish()
    desk.grant()
    grant = desk.store.root / "grants/grok/minotaur.json"
    snapshot = desk.store.root / "snapshots/minotaur/desk-a/00000001.json"

    def read() -> None:
        assert observe(desk.store, principal(), "minotaur", None, now).status == "current"

    def parse_directly() -> None:
        Grant.model_validate_json(grant.read_bytes())
        Snapshot.model_validate_json(snapshot.read_bytes())

    baseline = [milliseconds(parse_directly) for _ in range(50)]
    print(f"\nbaseline, the same two files parsed directly: p95={p95(baseline):.2f} ms")
    report("observe", [milliseconds(read) for _ in range(50)], 250)


@pytest.mark.parametrize(("client", "budget"), [("grok", 500), ("dot", 600)])
def test_authenticated_reads(desk, issuer, client, budget):
    desk.publish()
    desk.grant(client)
    with RunningServer(create_app(desk.store, [issuer.client(client)])) as running:
        question = {"project": "minotaur"}
        token = issuer.token(client)
        calls = timed_calls(running.url, token, "observe_workstream", question, 20)
        report(f"{client} over MCP", asyncio.run(calls), budget)


def test_dispatch_speed(desk):
    with IsolatedUltron() as isolated:
        desk.register(isolated.new_session("desk-a"), str(isolated.work))
        desk.publish()
        desk.grant()
        runner = UltronRunner(ULTRON, isolated.env)
        order = (principal(), "fork", "minotaur", "desk-a", 1)
        samples = []

        for number in range(10):
            asked = request_task(desk.store, *order, f"request-{number:04d}", desk.now)
            digest = desk.store.request(asked.receipt_id).digest
            approve(desk.store, asked.receipt_id, digest, desk.now)
            started = time.perf_counter()
            receipt = dispatch(desk.store, asked.receipt_id, runner, desk.now)
            samples.append((time.perf_counter() - started) * 1000)
            assert receipt.outcome == "forked"
        report("dispatch", samples, 2000)
