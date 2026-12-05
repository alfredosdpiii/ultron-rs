"""The session goal (`/goal`): a person sets an objective and a background job works on it
in its own REPL until done. Only the person changes it; the job tests with the host's check
and ends it, naming the revision it worked on.

Includes pstack overnight trust-loop primitives: `goal.record_decision(...)`,
`goal.read_decisions(...)`, and `await goal.audit(rlm)` (cross-family `show-me-your-work`).
"""

from __future__ import annotations

import csv
import datetime
import os
import subprocess
from pathlib import Path
from typing import Any

DECISION_COLUMNS = (
    "timestamp",
    "commit",
    "hypothesis",
    "artifact_check",
    "outcome",
    "child_id",
    "stuck_after_s",
)


def _sanitize_tsv_cell(value: Any) -> str:
    return str(value or "").replace("\t", " ").replace("\r", " ").replace("\n", " ").strip()


def _current_short_head(cwd: Path) -> str:
    proc = subprocess.run(
        ["git", "-C", str(cwd), "rev-parse", "--short", "HEAD"],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.stdout.strip() if proc.returncode == 0 else ""


def _recent_git_log(cwd: Path, limit: int = 12) -> str:
    proc = subprocess.run(
        ["git", "-C", str(cwd), "log", "--oneline", "--stat", f"-n{limit}"],
        capture_output=True,
        text=True,
        check=False,
    )
    return proc.stdout.strip() if proc.returncode == 0 else "(no git history)"


class Goal:
    def __init__(self, bridge):
        self._bridge = bridge

    async def get(self):
        """The goal (objective, revision, status, rounds, check command, last check run), or None."""
        return await self._bridge.request('goal.get', {})

    async def check(self):
        """Run the goal's check command on the host.
        Returns {"passed", "exit_code", "timed_out", "output", "paused"}.
        Ten failing checks in a row with the same result pause the goal ("paused": True)."""
        return await self._bridge.request('goal.check', {})

    async def complete(self, revision, summary, evidence):
        """Declare the goal done with a non-empty list of concrete evidence strings.
        With a check command the host runs it now and completes only if it exits 0.
        Returns {"complete": bool, "status": ..., "check": ...}."""
        return await self._bridge.request('goal.complete', {
            'revision': revision, 'summary': summary, 'evidence': list(evidence),
        })

    async def blocked(self, revision, reason):
        """Declare that something outside you blocks the goal (with a check command: after 3 checks)."""
        return await self._bridge.request('goal.blocked', {'revision': revision, 'reason': reason})

    def record_decision(
        self,
        hypothesis: str,
        outcome: str,
        *,
        artifact_check: str = "",
        commit: str | None = None,
        child_id: str = "",
        stuck_after_s: int | None = None,
        slug: str = "decisions",
        cwd: str | os.PathLike[str] | None = None,
    ) -> dict[str, Any]:
        """Append one row to `.audit/<slug>.tsv` for pstack's overnight decision trail."""
        root = Path(cwd) if cwd is not None else Path.cwd()
        audit_dir = root / ".audit"
        audit_dir.mkdir(parents=True, exist_ok=True)
        tsv_path = audit_dir / f"{slug}.tsv"
        needs_header = not tsv_path.exists() or tsv_path.stat().st_size == 0

        resolved_commit = commit if commit is not None else _current_short_head(root)
        row = {
            "timestamp": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "commit": _sanitize_tsv_cell(resolved_commit),
            "hypothesis": _sanitize_tsv_cell(hypothesis),
            "artifact_check": _sanitize_tsv_cell(artifact_check),
            "outcome": _sanitize_tsv_cell(outcome),
            "child_id": _sanitize_tsv_cell(child_id),
            "stuck_after_s": _sanitize_tsv_cell("" if stuck_after_s is None else stuck_after_s),
        }
        with tsv_path.open("a", encoding="utf-8", newline="") as handle:
            writer = csv.DictWriter(handle, fieldnames=DECISION_COLUMNS, delimiter="\t")
            if needs_header:
                writer.writeheader()
            writer.writerow(row)
        return {"path": str(tsv_path), "row": row}

    def read_decisions(
        self,
        *,
        slug: str = "decisions",
        cwd: str | os.PathLike[str] | None = None,
    ) -> list[dict[str, str]]:
        """Read all rows from `.audit/<slug>.tsv`."""
        root = Path(cwd) if cwd is not None else Path.cwd()
        tsv_path = root / ".audit" / f"{slug}.tsv"
        if not tsv_path.is_file():
            return []
        with tsv_path.open("r", encoding="utf-8", newline="") as handle:
            return [dict(row) for row in csv.DictReader(handle, delimiter="\t")]

    async def audit(
        self,
        rlm: Any,
        *,
        slug: str = "decisions",
        cwd: str | os.PathLike[str] | None = None,
        reviewer_role: str = "verifier",
        timeout_ms: int = 420_000,
    ) -> dict[str, Any]:
        """Run an independent cross-family `show-me-your-work` morning audit over `.audit/<slug>.tsv`."""
        root = Path(cwd) if cwd is not None else Path.cwd()
        decisions = self.read_decisions(slug=slug, cwd=root)
        goal_state = await self.get()
        tsv_path = root / ".audit" / f"{slug}.tsv"
        git_log = _recent_git_log(root)

        brief = (
            f"READ-ONLY MORNING AUDIT (show-me-your-work) for goal in `{root}`. Do NOT edit files.\n"
            f"Goal state: {goal_state}\n"
            f"Decision trail ({len(decisions)} rows) at `{tsv_path}`:\n"
            + "\n".join(str(row) for row in decisions[-40:])
            + f"\n\nRecent git log:\n{git_log}\n\n"
            "Inspect the decision trail and commits skeptically:\n"
            "1. Flag unverified claims, skipped checks, loosened gates, "
            "silent fallbacks, or stalled children.\n"
            "2. Produce a concise report with an explicit `## Attention` section listing anything the human "
            "must review before trusting the run (or `None` if clean).\n"
            "3. Call `await rlm.finish('passed'|'failed', summary, evidence=[...], "
            "outputs={'verdict': 'CLEAN'|'ATTENTION'|'BLOCKED', 'attention': [...], 'report': '...'})`."
        )
        handle = await rlm.spawn(
            brief,
            name=f"goal-audit-{slug}",
            role=reviewer_role,
            worktree=False,
            cwd=str(root),
            timeout_ms=timeout_ms,
        )
        collected = await rlm.collect([handle])
        first_item = collected[0] if collected else None
        raw_entry = first_item.get("result") if isinstance(first_item, dict) else None
        entry = raw_entry if isinstance(raw_entry, dict) else {}
        outputs = entry.get("outputs") if isinstance(entry.get("outputs"), dict) else {}
        report = str(outputs.get("report") or entry.get("summary") or "").strip()
        default_verdict = "CLEAN" if entry.get("status") == "passed" else "ATTENTION"
        verdict = str(outputs.get("verdict") or default_verdict)
        attention = outputs.get("attention") if isinstance(outputs.get("attention"), list) else []

        report_path = root / ".audit" / f"{slug}-audit.md"
        report_path.parent.mkdir(parents=True, exist_ok=True)
        report_path.write_text(f"# Goal Audit ({verdict})\n\n{report}\n", encoding="utf-8")
        return {
            "verdict": verdict,
            "attention": attention,
            "report": report,
            "report_path": str(report_path),
            "decision_count": len(decisions),
        }

    def __repr__(self):
        return (
            "goal (await goal.get(), goal.check(), "
            "goal.complete(revision, summary, evidence), "
            "goal.blocked(revision, reason))"
        )
