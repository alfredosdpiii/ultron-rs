"""Ephemeral STITCH++ harness synthesis for PR diffs without modifying the target repo."""
from __future__ import annotations

import ast
import hashlib
import os
import re
from dataclasses import dataclass
from pathlib import Path

from autoreview_static_checks import _new_lines
from review_api import FileDiff

DEFAULT_STITCH_VERSION = "0.2.0"
MAX_EPHEMERAL_ENDPOINTS = 12
MAX_ENDPOINT_PARAMS = 6

_SKIP_DIR_PARTS = frozenset({
    "tests",
    "test",
    "testing",
    "migrations",
    "alembic",
    "scripts",
    "benchmarks",
    "examples",
    "docs",
})

_SIMPLE_TYPE_MAP: dict[str, tuple[str, str]] = {
    "str": ("Str[512]", "Str"),
    "bytes": ("Bytes[512]", "Bytes"),
    "int": ("I64", "I64"),
    "float": ("F64", "F64"),
    "bool": ("Bool", "Bool"),
}

_IDENT_RE = re.compile(r"[^A-Za-z0-9_]+")


@dataclass(frozen=True)
class EphemeralEndpoint:
    path: str
    module: str
    function: str
    params: tuple[tuple[str, str], ...]
    stitch_imports: tuple[str, ...]


def _is_candidate_python_path(path: str) -> bool:
    if not path.endswith(".py"):
        return False
    parts = Path(path).parts
    if any(part in _SKIP_DIR_PARTS for part in parts[:-1]):
        return False
    stem = Path(path).stem
    if stem in ("__init__", "conftest", "setup"):
        return False
    return not (stem.startswith("test_") or stem.endswith("_test"))


def _module_from_path(path: str) -> tuple[str, str] | None:
    rel = path[:-3] if path.endswith(".py") else path
    parts = [part for part in rel.split("/") if part]
    if not parts:
        return None
    if parts[0] == "src" and len(parts) > 1:
        parts = parts[1:]
    if any(not part.isidentifier() for part in parts):
        return None
    return ".".join(parts), parts[0]


def _annotation_name(node: ast.expr | None) -> str | None:
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return None


def _map_annotation(node: ast.expr | None) -> tuple[str, str] | None:
    if node is None:
        return None
    simple = _annotation_name(node)
    if simple in _SIMPLE_TYPE_MAP:
        return _SIMPLE_TYPE_MAP[simple]

    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.BitOr):
        return _map_optional_union(node.left, node.right)

    if isinstance(node, ast.Subscript) and _annotation_name(node.value) == "Optional":
        mapped = _map_annotation(node.slice)
        if mapped is None:
            return None
        return f"{mapped[0]} | None", mapped[1]
    return None


def _map_optional_union(left: ast.expr, right: ast.expr) -> tuple[str, str] | None:
    is_left_none = isinstance(left, ast.Constant) and left.value is None
    is_right_none = isinstance(right, ast.Constant) and right.value is None
    if is_left_none == is_right_none:
        return None
    other = right if is_left_none else left
    base_name = _annotation_name(other)
    if base_name not in _SIMPLE_TYPE_MAP:
        return None
    base_type, import_name = _SIMPLE_TYPE_MAP[base_name]
    return f"{base_type} | None", import_name


def _extract_endpoint(path: str, module: str, func: ast.FunctionDef) -> EphemeralEndpoint | None:
    if func.name.startswith("__") and func.name.endswith("__"):
        return None
    args = func.args
    if args.vararg or args.kwarg or args.posonlyargs:
        return None

    required_count = len(args.args) - len(args.defaults)
    required_args = args.args[:required_count]
    if not required_args or len(required_args) > MAX_ENDPOINT_PARAMS:
        return None
    if required_args[0].arg in ("self", "cls"):
        return None

    params: list[tuple[str, str]] = []
    imports: set[str] = set()
    for arg in required_args:
        mapped = _map_annotation(arg.annotation)
        if mapped is None:
            return None
        params.append((arg.arg, mapped[0]))
        imports.add(mapped[1])

    return EphemeralEndpoint(
        path=path,
        module=module,
        function=func.name,
        params=tuple(params),
        stitch_imports=tuple(sorted(imports)),
    )


def _endpoints_from_file(repo_root: str, item: FileDiff) -> list[EphemeralEndpoint]:
    if item.status == "deleted" or item.binary or not _is_candidate_python_path(item.path):
        return []
    mod_info = _module_from_path(item.path)
    added = _new_lines(item)
    if mod_info is None or not added:
        return []

    full_path = Path(repo_root) / item.path
    if not full_path.is_file():
        return []
    try:
        tree = ast.parse(full_path.read_text(encoding="utf-8"))
    except (OSError, SyntaxError, UnicodeDecodeError):
        return []

    module_name = mod_info[0]
    found: list[EphemeralEndpoint] = []
    for node in tree.body:
        if not isinstance(node, ast.FunctionDef):
            continue
        end_line = getattr(node, "end_lineno", node.lineno) or node.lineno
        if not any(node.lineno <= line <= end_line for line in added):
            continue
        endpoint = _extract_endpoint(item.path, module_name, node)
        if endpoint is not None:
            found.append(endpoint)
    return found


def discover_ephemeral_python_endpoints(
    repo_root: str,
    files: list[FileDiff],
) -> list[EphemeralEndpoint]:
    """Find changed top-level Python functions with primitive signatures safe to fuzz."""
    endpoints: list[EphemeralEndpoint] = []
    for item in files:
        for endpoint in _endpoints_from_file(repo_root, item):
            endpoints.append(endpoint)
            if len(endpoints) >= MAX_EPHEMERAL_ENDPOINTS:
                return endpoints
    return endpoints


def _render_stitch_toml(name: str, repo_root: str, packages: list[str]) -> str:
    pkg_list = ", ".join(f'"{pkg}"' for pkg in packages)
    return (
        "[project]\n"
        f'name = "{name}"\n'
        'language = "python"\n'
        f'stitch_version = "{DEFAULT_STITCH_VERSION}"\n\n'
        "[source]\n"
        f'path = "{repo_root}"\n\n'
        "[python]\n"
        f"include = [{pkg_list}]\n\n"
        "[fuzz]\n"
        "timeout_ms = 2000\n"
    )


def _render_dockerfile() -> str:
    return (
        "ARG STITCH_BASE\n"
        "FROM ${STITCH_BASE}\n"
        "COPY --from=source . /src\n"
        "ENV PYTHONPATH=/src:/src/src\n"
        "RUN pip install --no-cache-dir --no-deps /src || true\n"
    )


def _render_harness_python(endpoints: list[EphemeralEndpoint]) -> str:
    all_imports = sorted({imp for ep in endpoints for imp in ep.stitch_imports})
    import_line = f"from stitch import {', '.join(all_imports)}\n" if all_imports else ""

    lines = [
        "import stitch",
        import_line.rstrip(),
        "",
    ]
    for index, ep in enumerate(endpoints):
        alias = f"_target_{index}"
        lines.append(f"from {ep.module} import {ep.function} as {alias}")

    lines.append("")
    for index, ep in enumerate(endpoints):
        alias = f"_target_{index}"
        safe_name = _IDENT_RE.sub("_", f"ep_{index}_{ep.function}").strip("_")
        sig = ", ".join(f"{pname}: {ptype}" for pname, ptype in ep.params)
        call_args = ", ".join(pname for pname, _ in ep.params)
        lines.extend([
            "@stitch.endpoint(bails_on=(ValueError, TypeError, KeyError, LookupError))",
            f"def {safe_name}({sig}):",
            f"    {alias}({call_args})",
            "",
        ])
    return "\n".join(lines)


def write_ephemeral_python_harness(
    ephemeral_dir: Path,
    repo_root: str,
    endpoints: list[EphemeralEndpoint],
) -> tuple[str, list[str]]:
    """Materialize a self-contained STITCH++ Python harness outside the target repo."""
    repo_slug = _IDENT_RE.sub("-", os.path.basename(os.path.abspath(repo_root))).strip("-") or "repo"
    key_material = "|".join(f"{ep.module}.{ep.function}" for ep in endpoints)
    digest = hashlib.sha256(key_material.encode("utf-8")).hexdigest()[:10]
    name = f"ephemeral-{repo_slug}-{digest}"

    packages = sorted({ep.module.split(".")[0] for ep in endpoints})
    harness_dir = ephemeral_dir / "harness"
    harness_dir.mkdir(parents=True, exist_ok=True)

    (ephemeral_dir / "stitch.toml").write_text(
        _render_stitch_toml(name, os.path.abspath(repo_root), packages),
        encoding="utf-8",
    )
    (ephemeral_dir / "Dockerfile").write_text(_render_dockerfile(), encoding="utf-8")
    (harness_dir / "diff_targets.py").write_text(
        _render_harness_python(endpoints),
        encoding="utf-8",
    )
    matched_paths = sorted({ep.path for ep in endpoints})
    return name, matched_paths
