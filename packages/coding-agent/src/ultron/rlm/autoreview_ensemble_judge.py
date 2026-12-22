"""Targeted adjudication of the ensemble's highest or disputed correctness findings by the opposite model family.

For the most serious findings one frame per finding, run through the review's own `Frames`, asks the other approved
model whether the code shown supports the claim (each configured Anthropic model, Opus, Sonnet and Haiku -> Terra; Terra -> Sonnet). The judge
sees the claim, the diff hunk and the source, never the finder's reasoning. A `supported` or `refuted` verdict counts
only when its evidence quotes the hunk or source shown for that same finding; any other reply, a lane model outside
that allowlist or a failed frame leaves the finding unproved, and no other model is tried.
"""

from __future__ import annotations

import re
from typing import Any, Callable, NamedTuple

import autoreview_ensemble as ensemble
from review_api import _text

PHASE = "adjudicate"
SONNET = "claude-subscription/claude-sonnet-5-5"
HAIKU = ensemble.DEFAULT_OPS_ANTHROPIC
OPPOSITE = {
    ensemble.DEFAULT_CORE_ANTHROPIC: ensemble.DEFAULT_CORE_OPENAI,
    SONNET: ensemble.DEFAULT_CORE_OPENAI,
    HAIKU: ensemble.DEFAULT_CORE_OPENAI,
    ensemble.DEFAULT_CORE_OPENAI: SONNET,
}
MAX_ADJUDICATED = 6
HIGH_LEVELS = ("critical", "high")
PROVES = "supported"
VERDICTS = (PROVES, "refuted", "unclear")
DECIDES = (PROVES, "refuted")
CONTRACT: dict[str, Any] = {
    "type": "object",
    "properties": {"verdict": {"enum": list(VERDICTS)}, "evidence": {"type": "string"}},
    "required": ["verdict", "evidence"],
}
TASK = """You judge one claim about a code change. You see the claim, the diff hunk and the source around the line
(and any cited source); you do not see how the claim was reached. Decide from the code shown alone.
- "supported": the code shown itself shows what the claim says. In "evidence", copy ONLY the deciding source line(s) verbatim from the hunk or source shown (no commentary, line numbers, or backticks).
- "refuted": the code shown shows otherwise. In "evidence", copy ONLY the deciding source line(s) verbatim from the hunk or source shown (no commentary, line numbers, or backticks).
- "unclear": the claim needs facts the code shown does not contain, or you cannot tell.
Reply with {"verdict": ..., "evidence": ...} only."""


def opposite_model(lane_model: str | None) -> str | None:
    return OPPOSITE.get(lane_model or "")


def _lane(finding: dict[str, Any]) -> str | None:
    source = str(finding.get("source") or "")
    return source.removeprefix("deep:") if source.startswith("deep:") else None


def _level(finding: dict[str, Any]) -> str | None:
    return ensemble.to_level(finding.get("level") or finding.get("severity"))


def eligible(finding: dict[str, Any]) -> bool:
    """A deep-lane finding with no test run behind it, at a high level or disputed (the lane's stated level and the
    level it was capped to differ)."""
    if (
        finding.get("test_run")
        or _lane(finding) is None
        or finding.get("source") in ensemble.PROVED_SOURCES
    ):
        return False
    stated = ensemble.to_level(finding.get("finder_level"))
    return _level(finding) in HIGH_LEVELS or (
        stated is not None and stated != _level(finding)
    )


def state(finding: dict[str, Any], hunk: str, window: str) -> str:
    return (
        f"CLAIM about {finding['file']} line {finding['line']}: {_text(finding.get('claim'), 400)}\n\n"
        f"DIFF HUNK (new-file line numbers):\n{hunk}\n\n"
        f"SOURCE AROUND THE LINE (> marks it):\n{window}"
    )


_HUNK_GUTTER = re.compile(r"^ *\d* [-+ ] ")
_WINDOW_GUTTER = re.compile(r"^[> ] *\d+ \| ")
_QUOTED_GUTTER = re.compile(r"^[>\s]*(?:\d+\s*)?[|+-]?(?:\s+|$)")
_NOTHING_SHOWN = ("(no hunk)", "(source unavailable)")


def _squash(text: str) -> str:
    return " ".join(text.split())


def _has_content(evidence: str) -> bool:
    """Whether the quote says something beyond gutters: a line number or mark, or a blank line, proves nothing."""
    return any(
        char.isalnum()
        for line in evidence.splitlines()
        for char in _QUOTED_GUTTER.sub("", line)
    )


_FENCE_SPAN = re.compile(r"```(?:[A-Za-z0-9_+-]*\n)?(.*?)```", re.S)
_INLINE_SPAN = re.compile(r"`([^`\n]+)`")
_MIN_EXTRACTED_CHARS = 6


def _matches_shown(candidate: str, hunk: str, window: str) -> bool:
    if not _has_content(candidate):
        return False
    quote = _squash(candidate)
    for shown, gutter in ((hunk, _HUNK_GUTTER), (window, _WINDOW_GUTTER)):
        lines = [] if shown in _NOTHING_SHOWN else shown.splitlines()
        if quote in _squash("\n".join(lines)) or quote in _squash(
            "\n".join(gutter.sub("", line) for line in lines)
        ):
            return True
    return False


def quotes_shown(evidence: object, hunk: str, window: str) -> bool:
    """Whether `evidence` quotes consecutive lines of the hunk or of the source window (directly, or in a
    backticked/fenced code span), with or without their gutters, and says something beyond a gutter."""
    if not isinstance(evidence, str) or not _has_content(evidence):
        return False
    if _matches_shown(evidence, hunk, window):
        return True
    spans = [*_FENCE_SPAN.findall(evidence), *_INLINE_SPAN.findall(evidence)]
    return any(
        len(_squash(span)) >= _MIN_EXTRACTED_CHARS and _matches_shown(span, hunk, window)
        for span in spans
    )


def _verdict(reply: object, question: "Question") -> str | None:
    if not isinstance(reply, dict) or reply.get("verdict") not in VERDICTS:
        return None
    if reply["verdict"] in DECIDES and not quotes_shown(
        reply.get("evidence"), question.hunk, question.window
    ):
        return None
    return reply["verdict"]


Finding = dict[str, Any]


class Question(NamedTuple):
    finding: Finding
    hunk: str
    window: str


class Plan(NamedTuple):
    by_model: dict[str, list[Question]]
    unjudged: int


def _plan(
    pool: list[dict[str, Any]],
    lane_models: dict[str, str],
    material: Callable[[dict[str, Any]], tuple[str, str] | None],
) -> Plan:
    """The questions to ask, by judge model, and how many findings had no approved judge or no code to show."""
    by_model: dict[str, list[Question]] = {}
    unjudged = 0
    for finding in pool:
        judge = opposite_model(lane_models.get(_lane(finding) or ""))
        shown = material(finding) if judge else None
        if judge is None or shown is None:
            unjudged += 1
        else:
            by_model.setdefault(judge, []).append(Question(finding, *shown))
    return Plan(by_model, unjudged)


def _record(out: dict[str, Any], finding: dict[str, Any], verdict: str) -> None:
    classified = "review" if verdict == "unclear" else verdict
    finding["blind"] = classified
    out["asked"] += 1
    out[classified] += 1


async def _ask(
    frames: Any,
    judge: str,
    batch: list[Question],
    out: dict[str, Any],
    *,
    thinking: str | None,
    cutoff: float | None,
) -> int:
    """Records each decided finding in `out`; returns how many got no usable verdict."""
    jobs = [("adjudicate", TASK, [state(*question)]) for question in batch]
    replies = await frames.run(
        PHASE, jobs, contract=CONTRACT, model=judge, thinking=thinking, cutoff=cutoff
    )
    unproved = len(batch)
    for question, reply in zip(batch, replies):
        verdict = _verdict(reply, question)
        if verdict is not None:
            _record(out, question.finding, verdict)
            unproved -= 1
    return unproved


async def adjudicate(
    frames: Any,
    findings: list[dict[str, Any]],
    lane_models: dict[str, str],
    material: Callable[[dict[str, Any]], tuple[str, str] | None],
    *,
    thinking: str | None,
    cutoff: float | None,
) -> dict[str, Any] | None:
    """Sets `finding["blind"]` to `supported`, `refuted` or `review` on each finding the opposite family decided.
    Returns the tally with `notes` (what stayed unproved and why), or None when nothing was eligible."""
    pool = sorted(
        (item for item in findings if eligible(item)), key=ensemble._level_index
    )
    if not pool:
        return None
    out: dict[str, Any] = {
        "asked": 0,
        "supported": 0,
        "refuted": 0,
        "review": 0,
        "notes": [],
    }
    plan = _plan(pool[:MAX_ADJUDICATED], lane_models, material)
    failed = plan.unjudged
    for judge, batch in plan.by_model.items():
        failed += await _ask(
            frames, judge, batch, out, thinking=thinking, cutoff=cutoff
        )
    if len(pool) > MAX_ADJUDICATED:
        out["notes"].append(
            f"Ensemble adjudication covers the {MAX_ADJUDICATED} most serious findings; "
            f"{len(pool) - MAX_ADJUDICATED} more stay unproved."
        )
    if failed:
        out["notes"].append(
            f"Ensemble adjudication got no usable verdict from an approved opposite-family judge "
            f"for {failed} finding(s) (a failed frame, or a verdict not backed by a quote of the code shown); "
            f"they stay unproved."
        )
    return out
