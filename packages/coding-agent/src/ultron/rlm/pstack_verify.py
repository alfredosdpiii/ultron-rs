from __future__ import annotations

import json
import os
import subprocess
import uuid
from pathlib import Path
from typing import Any, NamedTuple

PASS_VERDICTS = frozenset({"PASS", "PASS+NOTES"})


def git_stdout(target_dir: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", "-C", str(target_dir), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
    return proc.stdout.strip()


def git_patch_id(target_dir: Path, ref: str = "HEAD") -> str | None:
    show = subprocess.run(
        ["git", "-C", str(target_dir), "show", "--format=", "--patch", ref],
        capture_output=True,
        text=True,
        check=False,
    )
    if show.returncode != 0 or not show.stdout.strip():
        return None
    patch_proc = subprocess.run(
        ["git", "patch-id", "--stable"],
        input=show.stdout,
        capture_output=True,
        text=True,
        check=False,
    )
    if patch_proc.returncode != 0:
        return None
    tokens = patch_proc.stdout.strip().split()
    return tokens[0] if tokens else None


def _git_revision_info(target_dir: Path, ref: str = "HEAD") -> tuple[str, str, Path]:
    head = git_stdout(target_dir, "rev-parse", ref)
    tree = git_stdout(target_dir, "rev-parse", f"{ref}^{{tree}}")
    git_dir = Path(git_stdout(target_dir, "rev-parse", "--absolute-git-dir"))
    return head, tree, git_dir / "ultron-review" / "verifier-receipt.json"


def write_verifier_receipt(
    verdict: str,
    evidence: str,
    model_name: str,
    target_dir: Path,
    lanes: list[dict[str, Any]] | None = None,
    stitch_status: str | None = None,
    formal_status: str | None = None,
    bombadil_status: str | None = None,
    ref: str = "HEAD",
    expected_head: str | None = None,
) -> dict[str, Any]:
    normalized = verdict.strip().upper()
    if normalized not in ("PASS", "PASS+NOTES", "FAIL"):
        raise ValueError("verdict must be 'PASS', 'PASS+NOTES', or 'FAIL'")
    if not model_name.strip():
        raise ValueError("verifier_model is required when ULTRON_RLM_ROLES has no 'judgment' entry")

    head, tree, receipt_path = _git_revision_info(target_dir, ref)
    if expected_head is not None and head != expected_head:
        raise RuntimeError(
            f"verifier receipt refused: {ref} moved during verification "
            f"(started at {expected_head[:8]}, now {head[:8]})"
        )
    patch_id = git_patch_id(target_dir, head)
    receipt_path.parent.mkdir(parents=True, exist_ok=True)
    payload: dict[str, Any] = {
        "head": head,
        "tree": tree,
        "verdict": normalized,
        "verifierModel": model_name.strip(),
        "evidence": str(evidence).strip(),
    }
    for key, val in (
        ("patchId", patch_id),
        ("lanes", lanes),
        ("stitchStatus", stitch_status),
        ("formalStatus", formal_status),
        ("bombadilStatus", bombadil_status),
    ):
        if val is not None and val != "":
            payload[key] = val

    tmp_path = receipt_path.with_name(f"{receipt_path.name}.{os.getpid()}.{uuid.uuid4().hex[:8]}.tmp")
    tmp_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    tmp_path.replace(receipt_path)
    return {**payload, "path": str(receipt_path)}


def check_verifier_receipt(target_dir: Path, ref: str = "HEAD") -> dict[str, Any]:
    head, tree, receipt_path = _git_revision_info(target_dir, ref)
    if not receipt_path.is_file():
        return {
            "ok": False,
            "reason": f"missing verifier receipt at {receipt_path}",
            "match": None,
            "receipt": None,
            "path": str(receipt_path),
        }

    try:
        receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return {
            "ok": False,
            "reason": f"unreadable verifier receipt at {receipt_path}: {exc}",
            "match": None,
            "receipt": None,
            "path": str(receipt_path),
        }

    verdict = str(receipt.get("verdict") or "").strip().upper()
    model = str(receipt.get("verifierModel") or "").strip()
    if verdict not in PASS_VERDICTS or not model:
        reason = (
            f"verifier receipt at {receipt_path} has "
            f"verdict={verdict!r}, verifierModel={model!r}"
        )
        return {
            "ok": False,
            "reason": reason,
            "match": None,
            "receipt": receipt,
            "path": str(receipt_path),
        }

    match_kind = _match_receipt_revision(target_dir, ref, head, tree, receipt)
    if match_kind is None:
        reason = (
            f"verifier receipt at {receipt_path} does not match "
            f"{ref} ({head[:8]}) by head, tree, or patchId"
        )
        return {
            "ok": False,
            "reason": reason,
            "match": None,
            "receipt": receipt,
            "path": str(receipt_path),
        }

    return {
        "ok": True,
        "reason": "",
        "match": match_kind,
        "receipt": receipt,
        "path": str(receipt_path),
    }


def _match_receipt_revision(
    target_dir: Path,
    ref: str,
    head: str,
    tree: str,
    receipt: dict[str, Any],
) -> str | None:
    if receipt.get("head") == head:
        return "head"
    if receipt.get("tree") == tree:
        return "tree"
    recorded_patch = receipt.get("patchId")
    if isinstance(recorded_patch, str) and recorded_patch:
        current_patch = git_patch_id(target_dir, ref)
        if current_patch == recorded_patch:
            return "patchId"
    return None


def discover_verify_harness(
    target_dir: Path,
    verify_skill: str | None,
    features_dir: str | os.PathLike[str] | None,
) -> tuple[Path | None, list[Path]]:
    skill_path = _resolve_verify_skill(target_dir, verify_skill)
    feat_root = Path(features_dir) if features_dir is not None else (
        skill_path.parent / "features" if skill_path is not None else None
    )
    if feat_root is None or not feat_root.is_dir():
        return skill_path, []
    feature_files = sorted(p for p in feat_root.glob("*.md") if p.is_file())
    return skill_path, feature_files


def _resolve_verify_skill(target_dir: Path, verify_skill: str | None) -> Path | None:
    if verify_skill:
        candidate = Path(verify_skill)
        if not candidate.is_absolute():
            candidate = target_dir / candidate
        if candidate.is_dir():
            candidate = candidate / "SKILL.md"
        return candidate if candidate.is_file() else None

    for root_name in (".agents/skills", ".claude/skills"):
        skills_root = target_dir / root_name
        if not skills_root.is_dir():
            continue
        matches = sorted(skills_root.glob("verify-*/SKILL.md"))
        if matches:
            return matches[0]
    return None


def verify_swarm_lane_specs(
    target: str,
    target_dir: Path,
    skill_path: Path | None,
    feature_files: list[Path],
) -> list[tuple[str, str]]:
    skill_note = (
        f"Follow the repo verification harness at `{skill_path}` (Doctor -> Drive -> Evidence -> Cleanup)."
        if skill_path is not None
        else "Discover and run the repo's real CLI/UI/server binary to exercise the changed behavior live."
    )
    features_note = (
        "Relevant feature maps: " + ", ".join(str(path) for path in feature_files)
        if feature_files
        else "No feature map files found; exercise the primary changed user flows directly."
    )

    gates_brief = (
        f"READ-ONLY VERIFIER LANE (verify-gates) on `{target}` in `{target_dir}`. Do NOT edit files.\n"
        "1. Run the repo's build, lint, typecheck, test gates, and `loki pre-pr` "
        "on the committed head.\n"
        "2. Inspect the diff for any loosened gates (`#[allow(...)]`, `eslint-disable`, `noqa`, "
        "skipped tests, raised budgets, or allowlist entries). If found, include "
        "`COUNTERSIGN_REQUIRED: <reason>` in your summary and outputs.\n"
        "3. Call `await rlm.finish('passed'|'failed', summary, evidence=[...], "
        "outputs={'countersign_required': bool, 'countersign_reasons': [...]})`."
    )
    live_brief = (
        f"READ-ONLY VERIFIER LANE (verify-live) on `{target}` in `{target_dir}`. Do NOT edit files.\n"
        f"1. {skill_note}\n"
        f"2. {features_note}\n"
        "3. Prove the load-bearing behavior live on the real artifact. "
        "Never trust a claim without running it.\n"
        "4. Call `await rlm.finish('passed'|'failed', summary, evidence=[...])`."
    )
    fuzz_formal_brief = (
        f"VERIFIER LANE (verify-fuzz-formal) on `{target}` in `{target_dir}`. "
        "Do NOT edit product code in the repo.\n"
        "1. STITCH++ / stateful fuzzing: check `command -v stitch` or `uvx --offline --from "
        "stitch-fuzz==0.2.0 stitch` first. Reuse `stitch/<target>/` or synthesize a minimal "
        "ephemeral harness outside the repo in `~/.ultron/stitch/ephemeral/<repo>-<id>` and run "
        "`stitch build && stitch check && stitch probe --secs 30`. If Docker/PyPI is unavailable, "
        "fail over immediately to a deterministic stateful property fuzzer (>=10k ops, >=50 seeds) "
        "without retrying PyPI.\n"
        "2. Formal verification & upkeep: if formal specs exist (`specs/`, `*.tla`, `*.tla.ts`, `*.tla.py`, "
        "`*.qnt`, `test/laws/`, `.agents/skills/verify-formal-*`), run `ultron verify formal` "
        "(`tla-ts`, `tla-py`, `lynx`, `everystate`/`quint`) and `maintain-formal-verification-skill` "
        "(skip `statechart` wrapper), then report `in sync` | `updated` | "
        "`bug` | `blocked`. If stateful/retry/lock/parser/auth code changed with no spec yet, run "
        "`create-formal-verification-skill` directly.\n"
        "3. Bombadil UI fuzzing: if the repo has a web UI, TUI, or "
        "`~/.ultron/verify/<repo-id>/generative/ui-fuzz/manifest.toml`, run `ultron verify ui-fuzz` "
        "(maintaining specs in `<store>/generative/ui-fuzz/specs/` + `manifest.toml` and persisting "
        "trace outputs in `traces/`), and report `bombadil_status` "
        "(`passed` | `failed` | `skipped` | `not-applicable`).\n"
        "4. Call `await rlm.finish('passed'|'failed', summary, evidence=[...], "
        "outputs={'stitch_status': '...', 'formal_status': '...', 'bombadil_status': '...'})`."
    )
    diff_brief = (
        f"READ-ONLY VERIFIER LANE (verify-diff) on `{target}` in `{target_dir}`. Do NOT edit files.\n"
        f"1. Audit `git show {target}` (and recent branch commits) skeptically, checking blast radius "
        "on callers outside the diff (`blast-radius`).\n"
        "2. Block ONLY for real bugs a user would hit, failed gates, or wrong shipped docs. "
        "Put non-blocking nits or follow-ups in `left=[...]`.\n"
        "3. Call `await rlm.finish('passed'|'failed', summary, evidence=[...], left=[...])`."
    )
    return [
        ("verify-gates", gates_brief),
        ("verify-live", live_brief),
        ("verify-fuzz-formal", fuzz_formal_brief),
        ("verify-diff", diff_brief),
    ]


def _extract_lane_verdict(
    result: dict[str, Any],
) -> tuple[str, str, list[str], list[Any], dict[str, Any], bool]:
    """Unwrap host child result envelopes (`result['verdict']`) while tolerating flat verdict dicts."""
    child_status = str(result.get("status") or "").strip()
    check = result.get("check") if isinstance(result.get("check"), dict) else {}
    check_outcome = str(check.get("outcome") or "").strip()
    check_failed = check_outcome in ("contradicted", "invalid")

    nested = result.get("verdict")
    if isinstance(nested, dict):
        status = str(nested.get("status") or "failed").strip()
        if child_status and child_status != "succeeded":
            status = child_status
        summary_text = str(nested.get("summary") or result.get("error") or "").strip()
        raw_evidence = nested.get("evidence")
        raw_left = nested.get("left")
        outputs = nested.get("outputs") if isinstance(nested.get("outputs"), dict) else {}
    elif "verdict" not in result and child_status in ("passed", "failed", "blocked"):
        status = child_status
        summary_text = str(result.get("summary") or result.get("error") or "").strip()
        raw_evidence = result.get("evidence")
        raw_left = result.get("left")
        outputs = result.get("outputs") if isinstance(result.get("outputs"), dict) else {}
    else:
        status = "failed" if child_status in ("", "succeeded") else child_status
        default_msg = "missing verifier verdict (child did not call rlm.finish)" if child_status == "succeeded" else ""
        summary_text = str(result.get("error") or default_msg).strip()
        raw_evidence = []
        raw_left = []
        outputs = {}

    if check_failed:
        status = "failed"
        note = f"host check {check_outcome}"
        summary_text = f"{summary_text} ({note})" if summary_text else note

    evidence = [str(item).strip() for item in raw_evidence if str(item).strip()] if isinstance(raw_evidence, list) else []
    left = list(raw_left) if isinstance(raw_left, list) else []
    return status, summary_text, evidence, left, outputs, check_failed


def summarize_verify_swarm(collected: list[dict[str, Any]]) -> dict[str, Any]:
    lanes: list[dict[str, Any]] = []
    evidence_lines: list[str] = []
    countersign_reasons: list[str] = []
    stitch_status: str | None = None
    formal_status: str | None = None
    bombadil_status: str | None = None
    has_failure = not collected
    has_notes = False

    for entry in collected:
        result = entry.get("result") if isinstance(entry, dict) else None
        if not isinstance(result, dict):
            has_failure = True
            missing_id = entry.get("id") if isinstance(entry, dict) else ""
            lanes.append({
                "id": missing_id,
                "status": "failed",
                "summary": "missing result",
            })
            continue

        status, summary_text, evidence, left, outputs, check_failed = _extract_lane_verdict(result)

        if status != "passed" or not evidence or check_failed:
            has_failure = True
        if left:
            has_notes = True
        if outputs.get("stitch_status"):
            stitch_status = str(outputs["stitch_status"]).strip()
        if outputs.get("formal_status"):
            formal_status = str(outputs["formal_status"]).strip()
        if outputs.get("bombadil_status"):
            bombadil_status = str(outputs["bombadil_status"]).strip()
        if outputs.get("countersign_required") or "COUNTERSIGN_REQUIRED" in summary_text:
            reasons = outputs.get("countersign_reasons")
            if isinstance(reasons, list) and reasons:
                countersign_reasons.extend(str(r) for r in reasons)
            else:
                countersign_reasons.append(summary_text or "gate loosening detected")

        lane_id = str(entry.get("id") or "")
        lanes.append({
            "id": lane_id,
            "status": status,
            "summary": summary_text,
            "evidenceCount": len(evidence),
            "left": left,
        })
        evidence_lines.append(f"[{lane_id}:{status}] {summary_text}")

    verdict = "FAIL" if has_failure else ("PASS+NOTES" if has_notes else "PASS")
    return {
        "verdict": verdict,
        "lanes": lanes,
        "evidence": "\n".join(evidence_lines),
        "countersign_needed": bool(countersign_reasons),
        "countersign_reasons": countersign_reasons,
        "stitch_status": stitch_status,
        "formal_status": formal_status,
        "bombadil_status": bombadil_status,
    }


class _MergeTargets(NamedTuple):
    targets: list[tuple[Path, str]]
    unresolved: list[str]


def _item_worktree_target(item: Any) -> tuple[Path, str] | None:
    if not isinstance(item, dict):
        return None
    worktree = item.get("worktree")
    if not isinstance(worktree, dict):
        result = item.get("result")
        worktree = result.get("worktree") if isinstance(result, dict) else None
    if not isinstance(worktree, dict):
        return None
    wt_path = worktree.get("path")
    if not isinstance(wt_path, str) or not Path(wt_path).is_dir():
        return None
    return (Path(wt_path), str(worktree.get("commit") or "HEAD"))


def require_merge_verifiers(items: list[Any], cwd: Path) -> None:
    extracted = _extract_merge_targets(items, cwd)
    failures: list[str] = [
        f"unresolved merge item without worktree metadata: {item}"
        for item in extracted.unresolved
    ]
    for target_dir, ref in extracted.targets:
        check = check_verifier_receipt(target_dir, ref)
        if not check["ok"]:
            failures.append(f"{target_dir}@{ref}: {check['reason']}")
    if failures:
        joined = "; ".join(failures)
        raise RuntimeError(
            f"rlm.merge refused (require_verifier=True): {joined}. "
            "Run `await rlm.verify_swarm(...)` or spawn an independent verifier to call "
            "`rlm.write_verifier_receipt(...)`, or pass `require_verifier=False` for wording-only merges."
        )


def _extract_merge_targets(items: list[Any], cwd: Path) -> _MergeTargets:
    if not items:
        return _MergeTargets(targets=[(cwd, "HEAD")], unresolved=[])
    targets: list[tuple[Path, str]] = []
    unresolved: list[str] = []
    for item in items:
        target = _item_worktree_target(item)
        if target is not None:
            targets.append(target)
        else:
            unresolved.append(repr(item))
    return _MergeTargets(targets=targets, unresolved=unresolved)
