"""Candidate ledger one ensemble lane keeps across the rounds of an investigation."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any

from autoreview_deep_findings import _validate_finding_location, check_citations
from autoreview_deep_repo import Repo, _list
from review_api import _clip, _text

#: Every served result view starts with this; only these are carried over a round that asked for nothing.
SERVED_PREFIX = "Results of your requests"
CARRY_VIEW_CHARS = 6_000
CARRY_RESULT_CHARS = 12_000
CLAIM_CHARS = 240
WHY_CHARS = 300
REFUTED_CITATIONS = "evidence"
CANDIDATES_HEADER = (
    "Candidate findings kept by the host from your earlier rounds. Each stays in your report until you "
    "withdraw it: leaving one out of findings does not drop it, and you need not list it again. A candidate "
    'you checked and found false goes in refuted as {"lead": id, "why": "...", "evidence": [citations]}, '
    "citing the repository at the reviewed commit."
)
CHECKED_HEADER = (
    "Already checked in your earlier rounds "
    "(skip re-reading unless new evidence contradicts it):"
)
MAX_CHECKED = 20

_CandidateKey = tuple[str, int, str]
_RawFinding = dict[str, Any]


@dataclass
class _Candidate:
    key: _CandidateKey
    raw: _RawFinding
    cited: bool


@dataclass
class CandidateLedger:
    """Findings and checked notes one ensemble lane has recorded, in first-seen order."""

    entries: dict[int, _Candidate] = field(default_factory=dict)
    ids: dict[_CandidateKey, int] = field(default_factory=dict)
    last_id: int = 0
    withdrawn: list[int] = field(default_factory=list)
    checked: list[str] = field(default_factory=list)

    def update(self, repo: Repo, reply: _RawFinding) -> None:
        prior = set(self.entries)
        for raw in _list(reply.get("findings")):
            if isinstance(raw, dict):
                self._add(repo, raw)
        for item in _list(reply.get("refuted")):
            if isinstance(item, dict):
                self._withdraw(repo, item, prior)
        self._record_checked(reply.get("checked"))

    def findings(self) -> list[_RawFinding]:
        return [candidate.raw for candidate in self.entries.values()]

    def view(self) -> str | None:
        sections: list[str] = []
        budget = CARRY_VIEW_CHARS
        candidates = self._candidates_block(budget)
        if candidates:
            sections.append(candidates)
            budget -= len(candidates) + 2
        checked = self._checked_block(budget)
        if checked:
            sections.append(checked)
        return "\n\n".join(sections) if sections else None

    def _record_checked(self, raw_notes: Any) -> None:
        for note in _list(raw_notes):
            if not isinstance(note, str) or len(self.checked) >= MAX_CHECKED:
                continue
            cleaned = _text(note, CLAIM_CHARS)
            if cleaned and cleaned not in self.checked:
                self.checked.append(cleaned)

    def _candidates_block(self, budget: int) -> str | None:
        if not self.entries:
            return None
        lines: list[str] = []
        size = len(CANDIDATES_HEADER) + 1
        for ident, candidate in self.entries.items():
            path, line_number, claim = candidate.key
            line = f"  [{ident}] {path}:{line_number} {_clip(claim, CLAIM_CHARS)}"
            if size + len(line) + 1 > budget:
                break
            lines.append(line)
            size += len(line) + 1
        hidden = len(self.entries) - len(lines)
        if hidden:
            lines.append(
                f"  ... {hidden} more candidate(s) not shown; the host still keeps them."
            )
        return CANDIDATES_HEADER + "\n" + "\n".join(lines)

    def _checked_block(self, budget: int) -> str | None:
        if not self.checked or budget <= len(CHECKED_HEADER) + 20:
            return None
        lines: list[str] = []
        size = len(CHECKED_HEADER) + 1
        for note in self.checked:
            line = f"  - {note}"
            if size + len(line) + 1 > budget:
                break
            lines.append(line)
            size += len(line) + 1
        return CHECKED_HEADER + "\n" + "\n".join(lines) if lines else None

    def _add(self, repo: Repo, raw: _RawFinding) -> None:
        key = _candidate_key(repo, raw)
        if key is None:
            return
        cited = check_citations(repo, raw.get("evidence"), {})[1] is None
        ident = self.ids.get(key)
        if ident is None:
            self.last_id += 1
            self.ids[key] = self.last_id
            self.entries[self.last_id] = _Candidate(key, raw, cited)
        elif ident in self.entries and cited and not self.entries[ident].cited:
            self.entries[ident] = _Candidate(key, raw, cited)

    def _withdraw(self, repo: Repo, item: _RawFinding, prior: set[int]) -> None:
        lead = item.get("lead")
        if (
            type(lead) is not int
            or lead not in prior
            or not _text(item.get("why"), WHY_CHARS)
        ):
            return
        _citations, problem, _beyond = check_citations(
            repo, item.get(REFUTED_CITATIONS), {}
        )
        if problem is not None:
            return
        if self.entries.pop(lead, None) is not None:
            self.withdrawn.append(lead)


def _candidate_key(repo: Repo, raw: _RawFinding) -> _CandidateKey | None:
    """(tracked path, line, whole claim with its spacing normalized), or None when the finding names no
    real line of a tracked file or states no claim."""
    line, claim = raw.get("line"), raw.get("claim")
    if isinstance(line, str) and line.strip().isdecimal():
        line = int(line)
    if type(line) is not int or not isinstance(claim, str):
        return None
    path, number, problem = _validate_finding_location(repo, {**raw, "line": line})
    claim = " ".join(claim.split())
    return (path, number, claim) if problem is None and path and claim else None


def carried_results(views: list[str]) -> list[str]:
    return [
        _clip(view, CARRY_RESULT_CHARS)
        for view in views
        if view.startswith(SERVED_PREFIX)
    ]
