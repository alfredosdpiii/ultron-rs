from __future__ import annotations

import json
import os
import re
import subprocess
from collections import Counter
from pathlib import Path
from typing import Any

PROSE_WARN_BYTES = 12_000
WORKAROUND_PATTERN = re.compile(r"\b(HACK|WORKAROUND|FIXME|XXX)\b")
ENFORCEABLE_PROSE_PATTERNS = (
    ("lint-or-loki", re.compile(r"\b(never use|do not use|always use|must not|forbid|banned)\b", re.I)),
    ("test-gate", re.compile(r"\b(must pass|always run|before committing|before pushing)\b", re.I)),
    ("type-boundary", re.compile(r"\b(validate at|parse at|never pass null|non-empty)\b", re.I)),
)


def _agent_dir(override: str | os.PathLike[str] | None = None) -> Path:
    if override is not None:
        return Path(override)
    env_dir = os.environ.get("ULTRON_AGENT_DIR")
    if env_dir:
        return Path(env_dir)
    return Path.home() / ".ultron" / "agent"


def _mine_autoreview_lessons(agent_root: Path, min_occurrences: int) -> list[dict[str, Any]]:
    review_dir = agent_root / "autoreview"
    if not review_dir.is_dir():
        return []
    counts: Counter[str] = Counter()
    samples: dict[str, str] = {}
    for json_path in sorted(review_dir.glob("*.json")):
        try:
            data = json.loads(json_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            continue
        _collect_lesson_entries(data, counts, samples)
    return [
        {
            "source": "autoreview",
            "category": category,
            "count": count,
            "sample": samples.get(category, ""),
            "target_layer": "loki-rule-or-test",
        }
        for category, count in counts.most_common()
        if count >= min_occurrences
    ]


def _collect_lesson_entries(data: Any, counts: Counter[str], samples: dict[str, str]) -> None:
    if not isinstance(data, dict):
        return
    for section_key in ("lessons", "fates"):
        bucket = data.get(section_key)
        if not isinstance(bucket, dict):
            continue
        for entries in bucket.values():
            if isinstance(entries, list):
                _tally_lesson_list(entries, counts, samples)


def _tally_lesson_list(entries: list[Any], counts: Counter[str], samples: dict[str, str]) -> None:
    for item in entries:
        if not isinstance(item, dict):
            continue
        category = str(item.get("category") or item.get("kind") or item.get("rule") or "").strip()
        if not category:
            continue
        counts[category] += 1
        if category not in samples:
            snippet = item.get("text") or item.get("summary") or item.get("reason") or ""
            samples[category] = str(snippet)[:160]


def _mine_git_reverts(repo_path: Path, limit: int = 80) -> list[str]:
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(repo_path),
            "log",
            f"-n{limit}",
            "--oneline",
            "--grep=revert\\|regression\\|workaround\\|fixup",
            "-i",
        ],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return []
    return [line.strip() for line in proc.stdout.splitlines() if line.strip()]


def _mine_workarounds(repo_path: Path, limit: int = 40) -> list[str]:
    proc = subprocess.run(
        ["rg", "-n", "--max-count", "3", r"\b(HACK|WORKAROUND|FIXME|XXX)\b", str(repo_path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return []
    return [line.strip() for line in proc.stdout.splitlines()[:limit] if line.strip()]


def mine_correct_candidates(
    repo_dir: str | os.PathLike[str] = ".",
    *,
    min_occurrences: int = 2,
    agent_dir: str | os.PathLike[str] | None = None,
) -> dict[str, Any]:
    """Mine autoreview lessons, git reverts, and workaround comments for `/correct` structural fixes."""
    repo_path = Path(repo_dir).resolve()
    lessons = _mine_autoreview_lessons(_agent_dir(agent_dir), min_occurrences)
    reverts = _mine_git_reverts(repo_path)
    workarounds = _mine_workarounds(repo_path)
    return {
        "repo": str(repo_path),
        "recurring_lessons": lessons,
        "revert_commits": reverts,
        "workarounds": workarounds,
        "hierarchy": ["architecture", "type-or-loki-lint", "automated-test", "prose-last-resort"],
    }


def audit_prose_targets(repo_dir: str | os.PathLike[str] = ".") -> dict[str, Any]:
    """Scan agent-facing markdown docs (`AGENTS.md`, `CLAUDE.md`, skills) for `/no-prose` pruning."""
    repo_path = Path(repo_dir).resolve()
    candidates: list[Path] = []
    for name in ("AGENTS.md", "CLAUDE.md"):
        doc = repo_path / name
        if doc.is_file():
            candidates.append(doc)
    for root_name in (".agents/skills", ".claude/skills"):
        skills_root = repo_path / root_name
        if skills_root.is_dir():
            candidates.extend(sorted(skills_root.glob("**/SKILL.md")))

    reports: list[dict[str, Any]] = []
    for path in candidates:
        text = path.read_text(encoding="utf-8", errors="replace")
        size = len(text.encode("utf-8"))
        enforceable = _find_enforceable_prose_lines(text)
        reports.append({
            "path": str(path),
            "bytes": size,
            "oversized": size > PROSE_WARN_BYTES,
            "enforceable_line_count": len(enforceable),
            "sample_enforceable": enforceable[:8],
        })
    return {
        "repo": str(repo_path),
        "files": reports,
        "oversized_files": [item["path"] for item in reports if item["oversized"]],
    }


def _find_enforceable_prose_lines(text: str) -> list[dict[str, Any]]:
    hits: list[dict[str, Any]] = []
    for idx, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        for layer, pattern in ENFORCEABLE_PROSE_PATTERNS:
            if pattern.search(stripped):
                hits.append({"line": idx, "layer": layer, "text": stripped[:140]})
                break
    return hits


async def run_correct_loop(
    rlm: Any,
    repo_dir: str | os.PathLike[str] = ".",
    *,
    min_occurrences: int = 2,
    timeout_ms: int = 600_000,
) -> dict[str, Any]:
    """Mine recurring mistake classes and spawn a worktree worker to encode the top fix structurally."""
    mined = mine_correct_candidates(repo_dir, min_occurrences=min_occurrences)
    brief = (
        f"Run pstack `/correct` structural improvement in `{mined['repo']}`.\n"
        f"Mined candidates: {json.dumps(mined, indent=2)}\n"
        "Pick the highest-impact recurring mistake class (>= 2 occurrences) and encode its prevention "
        "at the highest layer possible (architecture > type/Loki lint rule > automated test; never add prose "
        "when code/lint/test can enforce it). Verify with real tests and call `await rlm.finish(...)`."
    )
    handle = await rlm.spawn(
        brief,
        name="pstack-correct",
        role="hard",
        worktree=True,
        cwd=mined["repo"],
        timeout_ms=timeout_ms,
    )
    return {"mined": mined, "handle": handle}


async def run_no_prose_audit(
    rlm: Any,
    target_file: str | os.PathLike[str],
    *,
    repo_dir: str | os.PathLike[str] = ".",
    timeout_ms: int = 420_000,
) -> dict[str, Any]:
    """Audit an agent-facing prose file for `/no-prose` conversion to code/lints and 3-arm blinded eval."""
    audit = audit_prose_targets(repo_dir)
    target = Path(target_file).resolve()
    brief = (
        f"READ-ONLY `/no-prose` audit of `{target}`. Do NOT edit files.\n"
        "Classify every rule/section in the file into one of:\n"
        "1. `encode-in-code`: convertible to a Loki rule, compiler/linter check, or unit test.\n"
        "2. `delete-redundant`: already enforced by toolchain/types or obvious to the model.\n"
        "3. `keep-ablation`: candidate to test via 3-arm blinded ablation eval "
        "(baseline vs full vs pruned).\n"
        "Return a compact markdown table with line ranges and call `await rlm.finish(...)`."
    )
    handle = await rlm.spawn(
        brief,
        name="pstack-no-prose",
        role="judgment",
        worktree=False,
        cwd=audit["repo"],
        timeout_ms=timeout_ms,
    )
    collected = await rlm.collect([handle])
    return {"audit": audit, "result": collected[0] if collected else None}
