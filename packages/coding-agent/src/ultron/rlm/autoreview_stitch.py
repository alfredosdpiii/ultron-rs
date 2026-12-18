"""STITCH++ diff-proving stage for `autoreview` and `/review`."""
from __future__ import annotations

import hashlib
import json
import os
import re
import secrets
import shutil
import subprocess
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from autoreview_static_checks import (
    MAX_STAGE_FINDINGS,
    EnvFn,
    Executor,
    Which,
    _finding,
    _new_lines,
    _Stage,
)
from autoreview_stitch_ephemeral import (
    DEFAULT_STITCH_VERSION,
    discover_ephemeral_python_endpoints,
    write_ephemeral_python_harness,
)
from review_api import FileDiff, _text

STITCH_ENV_FLAG = "ULTRON_REVIEW_STITCH"
STITCH_PROBE_SECS_ENV = "ULTRON_REVIEW_STITCH_SECS"
STITCH_DIR_ENV = "ULTRON_STITCH_DIR"
DEFAULT_PROBE_SECS = 20
MIN_PROBE_SECS = 5
MAX_PROBE_SECS = 120
STITCH_CMD_TIMEOUT_S = 180.0


def stitch_ephemeral_dir(name: str = "", repo_slug: str = "") -> Path:
    """Dedicated dir outside `/tmp` under `~/.ultron/verify/<repo>/generative/fuzz`."""
    override = os.environ.get(STITCH_DIR_ENV, "").strip()
    if override:
        base = Path(override).expanduser()
    elif repo_slug:
        verify_override = os.environ.get("ULTRON_VERIFY_DIR", "").strip()
        verify_root = (
            Path(verify_override).expanduser()
            if verify_override
            else Path.home() / ".ultron" / "verify"
        )
        base = verify_root / repo_slug / "generative" / "fuzz"
    else:
        base = Path.home() / ".ultron" / "stitch" / "ephemeral"
    target = base / name if name else base
    target.mkdir(parents=True, exist_ok=True)
    return target

_CRATE_PATH_RE = re.compile(r"\bcrates/([A-Za-z0-9_-]+)/")
_DISABLED_VALUES = frozenset({"0", "false", "no", "off"})


@dataclass(frozen=True)
class StitchTarget:
    name: str
    directory: str
    stitch_version: str | None
    matched_files: tuple[str, ...]
    ephemeral: bool = False


def _stitch_enabled() -> bool:
    raw = os.environ.get(STITCH_ENV_FLAG, "").strip().lower()
    return raw not in _DISABLED_VALUES


def _probe_seconds() -> int:
    raw = os.environ.get(STITCH_PROBE_SECS_ENV, "").strip()
    if not raw:
        return DEFAULT_PROBE_SECS
    try:
        parsed = int(raw)
    except ValueError:
        return DEFAULT_PROBE_SECS
    return max(MIN_PROBE_SECS, min(MAX_PROBE_SECS, parsed))


def _read_stitch_config(toml_path: Path) -> tuple[str | None, list[str]]:
    try:
        data = tomllib.loads(toml_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError):
        return None, []
    project = data.get("project")
    raw_version = (
        project.get("stitch_version")
        if isinstance(project, dict)
        else data.get("stitch_version")
    )
    stitch_version = (
        raw_version.strip()
        if isinstance(raw_version, str) and raw_version.strip()
        else None
    )
    prefixes: list[str] = []
    rust_cfg = data.get("rust")
    deps = rust_cfg.get("dependencies") if isinstance(rust_cfg, dict) else None
    if isinstance(deps, dict):
        for spec in deps.values():
            dep_path = spec.get("path") if isinstance(spec, dict) else None
            if not isinstance(dep_path, str):
                continue
            normalized = dep_path.removeprefix("/src/").strip("/")
            if normalized:
                prefixes.append(f"{normalized}/")
    raw_targets = data.get("targets")
    if isinstance(raw_targets, list):
        for item in raw_targets:
            if isinstance(item, str) and item.strip():
                prefixes.append(item.strip().strip("/") + "/")
    return stitch_version, prefixes


def _infer_covered_prefixes(harness_dir: Path, name: str, explicit: list[str]) -> tuple[str, ...]:
    prefixes: set[str] = {f"stitch/{name}/", *explicit}
    dockerfile = harness_dir / "Dockerfile"
    if dockerfile.is_file():
        try:
            text = dockerfile.read_text(encoding="utf-8", errors="replace")
        except OSError:
            text = ""
        for crate_dir in _CRATE_PATH_RE.findall(text):
            prefixes.add(f"crates/{crate_dir}/")
    return tuple(sorted(prefixes))


def _external_fuzz_root(repo_root: str) -> Path:
    verify_override = os.environ.get("ULTRON_VERIFY_DIR", "").strip()
    verify_root = (
        Path(verify_override).expanduser()
        if verify_override
        else Path.home() / ".ultron" / "verify"
    )
    return verify_root / _verify_repo_id(repo_root) / "generative" / "fuzz"


def discover_matching_harnesses(repo_root: str, changed_paths: list[str]) -> list[StitchTarget]:
    """Return every in-repo `stitch/<name>/` or external verify-store `generative/fuzz/<name>/` harness."""
    roots = [Path(repo_root) / "stitch", _external_fuzz_root(repo_root)]
    targets: list[StitchTarget] = []
    seen_names: set[str] = set()
    for stitch_root in roots:
        if not stitch_root.is_dir():
            continue
        for entry in sorted(stitch_root.iterdir()):
            if entry.name in seen_names:
                continue
            toml_path = entry / "stitch.toml"
            if not entry.is_dir() or not toml_path.is_file():
                continue
            version, explicit = _read_stitch_config(toml_path)
            prefixes = _infer_covered_prefixes(entry, entry.name, explicit)
            matched = tuple(
                path
                for path in changed_paths
                if any(path.startswith(prefix) for prefix in prefixes)
            )
            if not matched:
                continue
            seen_names.add(entry.name)
            targets.append(
                StitchTarget(
                    name=entry.name,
                    directory=str(entry),
                    stitch_version=version,
                    matched_files=matched,
                )
            )
    return targets


def resolve_stitch_command(version: str | None, which: Which) -> list[str] | None:
    """Resolve the pinned `uvx --from stitch-fuzz==<ver> stitch` or `stitch` binary."""
    uvx = which("uvx")
    if uvx and version:
        return [uvx, "--from", f"stitch-fuzz=={version}", "stitch"]
    stitch_bin = which("stitch")
    if stitch_bin:
        return [stitch_bin]
    if uvx:
        return [uvx, "--from", "stitch-fuzz", "stitch"]
    return None


def _parse_crashes(output: str) -> list[dict[str, Any]]:
    text = output.strip()
    if not text:
        return []
    parsed = json.loads(text)
    if isinstance(parsed, list):
        return [item for item in parsed if isinstance(item, dict)]
    if isinstance(parsed, dict) and isinstance(parsed.get("crashes"), list):
        return [item for item in parsed["crashes"] if isinstance(item, dict)]
    return []


def _crash_id(crash: dict[str, Any]) -> str | None:
    for key in ("id", "crash_id", "name"):
        val = crash.get(key)
        if isinstance(val, str) and val.strip():
            return val.strip()
    return None


def _crash_summary(crash: dict[str, Any]) -> str:
    parts = [
        str(crash.get(key)).strip()
        for key in ("signal", "error", "message", "summary", "location")
        if crash.get(key)
    ]
    return "; ".join(parts) if parts else "crash reproduced by STITCH++"


def _attach_target(
    crash_text: str,
    matched_files: tuple[str, ...],
    added_by_path: dict[str, set[int]],
) -> tuple[str, int]:
    chosen = matched_files[0]
    for path in matched_files:
        if path in crash_text or os.path.basename(path) in crash_text:
            chosen = path
            break
    added_lines = added_by_path.get(chosen)
    line = min(added_lines) if added_lines else 1
    return chosen, line


def _base_also_crashes(
    cmd: list[str],
    crash_id: str,
    base_rev: str,
    target_dir: str,
    env: dict[str, str],
    executor: Executor,
) -> bool:
    argv = [*cmd, "exec", crash_id, "--rev", base_rev]
    code, out = executor(argv, target_dir, env, STITCH_CMD_TIMEOUT_S)
    lowered = out.lower()
    if "no crash" in lowered:
        return False
    return code != 0 or "crash" in lowered or "panic" in lowered


def _is_missing_dep_output(output: str) -> bool:
    lowered = output.lower()
    return "modulenotfounderror" in lowered or "importerror" in lowered


def _run_harness_target(
    stage: _Stage,
    target: StitchTarget,
    base_rev: str | None,
    probe_secs: int,
    which: Which,
    executor: Executor,
    env: dict[str, str],
    added_by_path: dict[str, set[int]],
) -> None:
    cmd = resolve_stitch_command(target.stitch_version, which)
    if cmd is None:
        stage.skip("neither uvx nor stitch is installed")
        return

    for subcmd in (["build"], ["check"], ["probe", "--secs", str(probe_secs)]):
        code, out = executor([*cmd, *subcmd], target.directory, env, STITCH_CMD_TIMEOUT_S)
        if code != 0:
            if target.ephemeral and _is_missing_dep_output(out):
                detail = _text(out, 120)
                stage.skip(f"ephemeral stitch/{target.name} skipped (missing dep): {detail}")
                return
            stage.status = "failed"
            stage.note = f"stitch/{target.name} {' '.join(subcmd)} failed: {_text(out, 140)}"
            return

    code, crashes_out = executor([*cmd, "crashes", "--json"], target.directory, env, STITCH_CMD_TIMEOUT_S)
    if code != 0:
        stage.status = "failed"
        stage.note = f"stitch/{target.name} crashes --json failed: {_text(crashes_out, 140)}"
        return

    try:
        crashes = _parse_crashes(crashes_out)
    except json.JSONDecodeError as error:
        stage.status = "failed"
        stage.note = f"stitch/{target.name} crashes --json returned invalid JSON: {error}"
        return
    for crash in crashes:
        if len(stage.findings) >= MAX_STAGE_FINDINGS:
            break
        cid = _crash_id(crash)
        if cid is None:
            continue
        if base_rev and _base_also_crashes(cmd, cid, base_rev, target.directory, env, executor):
            continue
        summary = _crash_summary(crash)
        path, line = _attach_target(summary, target.matched_files, added_by_path)
        proof = f" (no crash on base {base_rev[:8]})" if base_rev else ""
        claim = f"STITCH++ harness `stitch/{target.name}` reproduced crash `{cid}`{proof}"
        stage.findings.append(
            _finding(
                "stitch",
                path,
                line,
                claim,
                summary,
                level="critical",
                category="bugs",
                tool="stitch",
                host_confirmed=True,
            )
        )
        stage.flagged.add(path)

    stage.files.extend(target.matched_files)


def has_stitch_targets(repo_root: str, files: list[FileDiff]) -> bool:
    """Whether any checked-in or ephemeral STITCH++ target covers this diff."""
    if not _stitch_enabled():
        return False
    changed_paths = [item.path for item in files if item.status != "deleted" and not item.binary]
    if discover_matching_harnesses(repo_root, changed_paths):
        return True
    return bool(discover_ephemeral_python_endpoints(repo_root, files))


def _canonicalize_remote(raw: str) -> str:
    text = raw.strip()
    for prefix in ("https://", "http://", "ssh://", "git://"):
        if text.startswith(prefix):
            text = text[len(prefix) :]
            break
    at_pos = text.find("@")
    slash_pos = text.find("/") if "/" in text else len(text)
    if 0 <= at_pos < slash_pos:
        text = text[at_pos + 1 :]
    colon = text.find(":")
    slash = text.find("/") if "/" in text else len(text)
    if 0 <= colon < slash:
        after = text[colon + 1 :]
        digits_end = len(after) - len(after.lstrip("0123456789"))
        if digits_end > 0 and digits_end < len(after) and after[digits_end] == "/":
            text = text[:colon] + after[digits_end:]
        else:
            text = f"{text[:colon]}/{after}"
    text = text.rstrip("/")
    if text.endswith(".git"):
        text = text[:-4]
    return text.lower()


def _git_stdout(repo_root: str, args: list[str]) -> str | None:
    try:
        out = subprocess.run(
            ["git", *args],
            cwd=repo_root,
            capture_output=True,
            text=True,
            check=False,
            env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"},
        )
    except OSError:
        return None
    val = out.stdout.strip()
    return val if out.returncode == 0 and val else None


def _sanitize_slug(name: str) -> str:
    return re.sub(r"[^A-Za-z0-9_-]+", "-", name).strip("-").lower() or "repo"


def _first_remote_url(repo_root: str) -> str | None:
    origin = _git_stdout(repo_root, ["config", "--get", "remote.origin.url"])
    if origin:
        return origin
    remotes = _git_stdout(repo_root, ["remote"])
    if not remotes:
        return None
    names = sorted(line.strip() for line in remotes.splitlines() if line.strip())
    if not names:
        return None
    return _git_stdout(repo_root, ["config", "--get", f"remote.{names[0]}.url"])


def _verify_repo_id(repo_root: str) -> str:
    """Match `verify_store::repo_id::repo_id_for` so all worktrees share `~/.ultron/verify/<repo-id>/`."""
    real = os.path.realpath(repo_root)
    remote = _first_remote_url(real)
    if remote:
        norm = _canonicalize_remote(remote)
        remote_name = next((seg for seg in reversed(norm.split("/")) if seg), os.path.basename(real))
        slug = _sanitize_slug(remote_name)
        digest = hashlib.sha256(norm.encode("utf-8")).hexdigest()[:12]
        return f"{slug}-{digest}"
    common = _git_stdout(real, ["rev-parse", "--git-common-dir"])
    if common:
        common_real = os.path.realpath(common if os.path.isabs(common) else os.path.join(real, common))
        slug_target = os.path.dirname(common_real) if os.path.basename(common_real) == ".git" else common_real
        slug = _sanitize_slug(os.path.basename(slug_target))
        digest = hashlib.sha256(common_real.encode("utf-8")).hexdigest()[:12]
        return f"{slug}-local-{digest}"
    slug = _sanitize_slug(os.path.basename(real))
    digest = hashlib.sha256(real.encode("utf-8")).hexdigest()[:12]
    return f"{slug}-dir-{digest}"


def _prepare_ephemeral_target(repo_root: str, files: list[FileDiff]) -> tuple[StitchTarget, Path] | None:
    endpoints = discover_ephemeral_python_endpoints(repo_root, files)
    if not endpoints:
        return None
    repo_id = _verify_repo_id(repo_root)
    base_name = os.path.basename(os.path.abspath(repo_root))
    slug = re.sub(r"[^A-Za-z0-9_-]+", "-", base_name).strip("-") or "repo"
    run_dir = stitch_ephemeral_dir(f"{slug}-{os.getpid()}-{secrets.token_hex(4)}", repo_slug=repo_id)
    name, matched = write_ephemeral_python_harness(run_dir, repo_root, endpoints)
    target = StitchTarget(
        name=name,
        directory=str(run_dir),
        stitch_version=DEFAULT_STITCH_VERSION,
        matched_files=tuple(matched),
        ephemeral=True,
    )
    return target, run_dir


def _resolve_stitch_targets(
    repo_root: str,
    files: list[FileDiff],
) -> tuple[list[StitchTarget], Path | None]:
    changed_paths = [item.path for item in files if item.status != "deleted" and not item.binary]
    targets = discover_matching_harnesses(repo_root, changed_paths)
    covered_paths = {path for target in targets for path in target.matched_files}
    uncovered_files = [item for item in files if item.path not in covered_paths]
    if not uncovered_files:
        return targets, None
    prepared = _prepare_ephemeral_target(repo_root, uncovered_files)
    if prepared is None:
        return targets, None
    ephemeral_target, ephemeral_dir = prepared
    targets.append(ephemeral_target)
    return targets, ephemeral_dir


def run_stitch_stage(
    stage: _Stage,
    repo_root: str,
    files: list[FileDiff],
    base_rev: str | None,
    which: Which,
    executor: Executor,
    env_fn: EnvFn,
) -> None:
    """Run matching checked-in or ephemeral STITCH++ harnesses and prove crashes against `base_rev`."""
    if not _stitch_enabled():
        stage.skip(f"disabled via {STITCH_ENV_FLAG}")
        return

    targets, ephemeral_dir = _resolve_stitch_targets(repo_root, files)
    if not targets:
        stage.skip("no stitch/ harness or fuzzable diff targets found")
        return

    if not which("docker"):
        if ephemeral_dir is not None:
            shutil.rmtree(ephemeral_dir, ignore_errors=True)
        stage.skip("docker is not installed")
        return

    env = dict(env_fn())
    env.setdefault("BUILDX_BUILDER", "default")
    added_by_path = {item.path: _new_lines(item) for item in files}
    probe_secs = _probe_seconds()

    try:
        for target in targets:
            _run_harness_target(stage, target, base_rev, probe_secs, which, executor, env, added_by_path)
            if stage.status in ("failed", "skipped"):
                return
    finally:
        if ephemeral_dir is not None and not stage.findings:
            shutil.rmtree(ephemeral_dir, ignore_errors=True)
