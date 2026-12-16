"""Ensemble mode: three single-context investigator lanes (two core, one ops) over the whole change at once."""
from __future__ import annotations

import asyncio
import functools
from dataclasses import dataclass, replace
from typing import Any, Callable, Literal, NamedTuple

import autoreview_deep as deep
from autoreview_api_rules import capped_level, generic_reason, parse_rules, to_level
from autoreview_deep import _build_diff_lines
from autoreview_deep_investigate import investigate
from autoreview_deep_repo import MAX_DEEP_FINDINGS, Repo
from review_api import FileDiff, Runner, _text
from review_prompts import DEEP_RULES, FINDING_RULES, SEVERITY_RUBRIC

MODE = "ensemble"
DEFAULT_CORE_ANTHROPIC = "claude-subscription/claude-opus-5-5"
DEFAULT_CORE_OPENAI = "cliproxyapi/gpt-6.1-terra"
DEFAULT_OPS_ANTHROPIC = "claude-subscription/claude-haiku-5-5"
#: Tried in order when a lane's model fails (quota, provider error, broken contract).
DEFAULT_FALLBACK_MODELS = ("claude-subscription/claude-sonnet-5-5", "claude-subscription/claude-haiku-5-5")
#: Above this many changed lines core-opus thinks at medium: measured, high timed out on 3.5k+ line changes.
LARGE_DIFF_LINES = 2_500
CORE_ROUNDS = 10
OPS_ROUNDS = 8

CORE_PART = """Your part: the whole change. No other pass reviews the changed lines, so you do: read every hunk,
then follow the code out of the diff to callers, siblings, tests and configuration until each new behaviour is
proven right or wrong. Report correctness, security and data-loss defects first."""

OPS_PART = """Your part: operations. The changed lines in deployment, configuration, migrations, workflows, scripts,
dependency manifests, environment variables and error handling: what breaks when this ships, is rolled back or
runs next to the previous version."""

SWEEP_PART = """Gap sweep. Your earlier findings are listed below. Look again, fresh, ONLY for real defects
not yet listed: code paths, callers or files you did not read. Do not repeat a listed finding. Zero new findings
is a normal answer."""


@dataclass(frozen=True)
class EnsembleLaneSpec:
    name: str
    role: Literal["core", "ops"]
    model: str
    thinking: str
    max_rounds: int
    sweep: bool
    fallback_models: tuple[str, ...] = ()


#: (records, raw findings) of one attempt.
Attempt = tuple[list[dict[str, Any]], list[Any]]


class LaneOutcome(NamedTuple):
    model: str
    attempt: Attempt
    fallback_notes: list[str]


def _fallbacks(lane: EnsembleLaneSpec) -> tuple[str, ...]:
    if lane.role == "ops" and lane.model == DEFAULT_OPS_ANTHROPIC:
        return ()
    return tuple(model for model in DEFAULT_FALLBACK_MODELS if model != lane.model)


def build_ensemble_plan(changed_lines: int, finder_models: list[str]) -> list[EnsembleLaneSpec]:
    """The three lanes; `finder_models`, when given, replace the default models in turn."""
    opus_thinking = "high" if changed_lines <= LARGE_DIFF_LINES else "medium"
    lanes = [
        EnsembleLaneSpec("core-opus", "core", DEFAULT_CORE_ANTHROPIC, opus_thinking, CORE_ROUNDS, True),
        EnsembleLaneSpec("core-openai", "core", DEFAULT_CORE_OPENAI, "high", CORE_ROUNDS, True),
        EnsembleLaneSpec("ops-haiku", "ops", DEFAULT_OPS_ANTHROPIC, "high", OPS_ROUNDS, False),
    ]
    if finder_models:
        lanes = [replace(lane, model=finder_models[index % len(finder_models)]) for index, lane in enumerate(lanes)]
    return [replace(lane, fallback_models=_fallbacks(lane)) for lane in lanes]


def open_repo(root: str, rev: str, runner: Runner | None, diff_text: str) -> Repo:
    repo = Repo(root, rev, runner)
    if not repo.files():
        raise RuntimeError("the reviewed commit could not be read")
    repo.diff_by_file = deep.index_diff(diff_text)
    return repo


def base_views(diff_text: str, diff_range: str, extra: list[str]) -> list[str]:
    scope = (
        f"The change under review is exactly the commits {diff_range}. Review only what they change; "
        "history before them is context, not the change."
    )
    return [scope, deep.diff_view(diff_text), *(part for part in extra if part)]


def lane_task(role: str) -> str:
    rules = DEEP_RULES.format(
        executes=" and nothing is executed",
        notes_requests="",
        finding_rules=FINDING_RULES,
        test_requests="",
        test_evidence="",
    )
    return f"{rules}\n\n{CORE_PART if role == 'core' else OPS_PART}\n\n{SEVERITY_RUBRIC}"


def _listed_view(findings: list[Any]) -> str:
    lines = [
        f"- {_text(item.get('file'), 120)}:{item.get('line')} {_text(item.get('claim'), 200)}"
        for item in findings
        if isinstance(item, dict)
    ]
    return "Findings already listed:\n" + ("\n".join(lines) or "(none)")


def _raw_findings(reply: dict[str, Any]) -> list[Any]:
    found = reply.get("findings")
    return list(found) if isinstance(found, list) else []


def _failure(records: list[dict[str, Any]]) -> str | None:
    errors = [record.get("error") or "failed" for record in records if record["status"] == "failed"]
    return "; ".join(errors) if errors else None


async def _run_lane(lane: EnsembleLaneSpec, attempt: Callable[[EnsembleLaneSpec, str], Any]) -> LaneOutcome:
    """Run the lane on its model, then on each fallback in turn until an attempt has no failed frame."""
    chain = [lane.model, *lane.fallback_models]
    notes: list[str] = []
    for model, next_model in zip(chain, chain[1:]):
        records, raw = await attempt(lane, model)
        reason = _failure(records)
        if reason is None:
            return LaneOutcome(model, (records, raw), notes)
        notes.append(f"ensemble lane {lane.name}: {model} failed ({reason}); fell back to {next_model}")
    return LaneOutcome(chain[-1], await attempt(lane, chain[-1]), notes)


async def _attempt_lane(frames: Any, repo: Repo, views: list[str], lane: EnsembleLaneSpec, model: str, *,
                        cutoff: float | None, clock: Callable[[], float]) -> Attempt:
    """The attempt's records (its investigation, then its gap sweep when it ran one) and its raw findings."""
    look = functools.partial(
        investigate, frames, lane.name, repo=repo, model=model, thinking=lane.thinking,
        cutoff=cutoff, clock=clock, something_outside=False,
    )
    task = lane_task(lane.role)
    first = await look(views, rounds=lane.max_rounds, task_override=task)
    records, raw = [first["record"]], _raw_findings(first["reply"])
    left = lane.max_rounds - first["record"]["rounds"]
    if lane.sweep and first["record"]["status"] == "done" and left > 0:
        swept = await look([*views, _listed_view(raw)], rounds=left, task_override=f"{task}\n\n{SWEEP_PART}")
        records.append(swept["record"])
        raw += _raw_findings(swept["reply"])
    return records, raw


def _normalize(repo: Repo, lane: str, raw: list[Any], diff_lines: dict[str, set[int]],
               out: dict[str, Any]) -> int:
    kept = 0
    for item in raw[: MAX_DEEP_FINDINGS * 2]:
        finding, problem = deep.normalize_deep(
            repo, item, lane, diff_lines, capped_level, None, to_level, parse_rules
        )
        reason = generic_reason(finding) if finding is not None else None
        if finding is None:
            out["dropped"].append(f"{lane}: {problem}")
        elif reason:
            out["generic"].append(reason)
        else:
            out["findings"].append(finding)
            kept += 1
    return kept


def _record_lane(repo: Repo, lane: EnsembleLaneSpec, outcome: LaneOutcome,
                 diff_lines: dict[str, set[int]], out: dict[str, Any]) -> list[str]:
    """Add the lane's findings, record and fallback notes to `out`; returns its failed frames, described."""
    model, (records, raw), notes = outcome
    kept = _normalize(repo, lane.name, raw, diff_lines, out)
    out["lanes"].append(dict(records[0], model=model, thinking=lane.thinking, findings=kept,
                             sweep=records[1] if len(records) > 1 else None))
    out["fallbacks"] += notes
    return [f"{lane.name} ({record.get('error', '')})" for record in records if record["status"] == "failed"]


async def run_ensemble(frames: Any, repo: Repo, lanes: list[EnsembleLaneSpec], *, files: list[FileDiff],
                       base_views: list[str], cutoff: float | None,
                       clock: Callable[[], float]) -> dict[str, Any]:
    """Run every lane at once; returns normalized `findings`, one `lanes` record per lane, `generic`, `dropped` and
    `fallbacks` notes, and `incomplete` naming the lanes whose whole model chain failed (failing the review closed)."""
    attempt = functools.partial(_attempt_lane, frames, repo, base_views, cutoff=cutoff, clock=clock)
    outcomes = await asyncio.gather(*(_run_lane(lane, attempt) for lane in lanes))
    out: dict[str, Any] = {"findings": [], "lanes": [], "generic": [], "dropped": [], "fallbacks": [],
                           "incomplete": []}
    diff_lines = _build_diff_lines(files)
    failed = [
        text for lane, outcome in zip(lanes, outcomes) for text in _record_lane(repo, lane, outcome, diff_lines, out)
    ]
    if failed:
        out["incomplete"].append(f"{len(failed)} ensemble lane frame(s) failed: {', '.join(failed)}")
    return out
