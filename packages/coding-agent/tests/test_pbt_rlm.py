"""Seeded property tests for Python RLM runtime_console, autoreview routing, and review_api helpers."""

from __future__ import annotations

import ast
import importlib
import sys
import unittest
from pathlib import Path
from types import SimpleNamespace
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))


def _load(name: str) -> Any:
    return importlib.import_module(name)


agent_class_ast = _load("agent_class_ast")
autoreview_api = _load("autoreview_api")
autoreview_api_guides = _load("autoreview_api_guides")
review_api_types = _load("review_api_types")
runtime_console = _load("runtime_console")


class Rng:
    def __init__(self, seed: int) -> None:
        self.state = (seed ^ 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF

    def next(self) -> int:
        self.state = (self.state + 0x9E3779B97F4A7C15) & 0xFFFFFFFFFFFFFFFF
        z = self.state
        z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & 0xFFFFFFFFFFFFFFFF
        z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & 0xFFFFFFFFFFFFFFFF
        return (z ^ (z >> 31)) & 0xFFFFFFFFFFFFFFFF

    def below(self, bound: int) -> int:
        return self.next() % bound

    def pick(self, items: list[Any] | tuple[Any, ...]) -> Any:
        return items[self.below(len(items))]


def _make_chunks(rng: Rng) -> tuple[list[Any], int, int, bool]:
    risky_tokens = ("migration", "auth", "security", "lock", "billing", "payment", "schema")
    safe_dirs = ("src/ui", "src/utils", "src/format", "crates/theme/src")
    chunks: list[Any] = []
    prod_lines = 0
    prod_files: set[str] = set()
    has_risky = False

    for i in range(1 + rng.below(6)):
        kind = rng.pick(["code", "code", "test", "docs"])
        if rng.below(5) == 0:
            path = f"src/{rng.pick(risky_tokens)}/mod_{i}.py"
            has_risky = True
        else:
            path = f"{rng.pick(safe_dirs)}/file_{i}{rng.pick(['.rs', '.py', '.tsx', '.md'])}"
        lines = [SimpleNamespace(kind=rng.pick(["+", "-", " "]), text="x") for _ in range(rng.below(40))]
        chunks.append(SimpleNamespace(kind=kind, path=path, hunks=[SimpleNamespace(lines=lines)]))
        if kind == "code":
            prod_files.add(path)
            prod_lines += sum(1 for entry in lines if entry.kind in ("+", "-"))

    return chunks, prod_lines, len(prod_files), has_risky


class TestPbtRlm(unittest.TestCase):
    def test_pbt_runtime_console_and_ast(self) -> None:
        protected = frozenset({"rlm", "bash", "read", "edit", "write", "state"})
        safe_names = ("alpha", "beta", "count", "item", "res")
        prot_list = sorted(protected)

        for seed in range(200):
            rng = Rng(seed)
            pname = rng.pick(prot_list)
            sname = rng.pick(safe_names)
            bad_src = rng.pick([
                f"{pname} = {seed}",
                f"{pname}: int = {seed}",
                f"for {pname} in range(2): pass",
                f"import math as {pname}",
                f"from math import sin as {pname}",
                f"def f():\n    global {pname}\n    {pname} = 1",
                f"({pname} := {seed})",
                f"def {pname}(): return 1",
                f"class {pname}: pass",
            ])
            with self.assertRaises(runtime_console.ReplGlobalOverwrite, msg=f"seed {seed}: {bad_src}"):
                runtime_console._check_protected_overwrites(ast.parse(bad_src), protected)

            good_src = rng.pick([
                f"{sname} = {seed}",
                f"def helper({pname}=1):\n    {pname} = 2\n    return {pname}",
                f"[{pname} for {pname} in range(3)]",
                f"class Local:\n    {pname} = {seed}",
            ])
            runtime_console._check_protected_overwrites(ast.parse(good_src), protected)

            ident = "".join(rng.pick(["User", "Auth", "Token", "API", "Json", "Http", "V2"]) for _ in range(1 + rng.below(4)))
            kebab = agent_class_ast._kebab(ident)
            self.assertEqual(kebab, kebab.lower())
            self.assertGreater(len(kebab), 0)

    def test_pbt_autoreview_and_runtime_invariants(self) -> None:
        for seed in range(200):
            rng = Rng(seed)
            chunks, prod_lines, prod_file_count, has_risky = _make_chunks(rng)
            mode = autoreview_api_guides._pick_auto_mode(chunks)
            expected = "fast" if (prod_lines <= 80 and prod_file_count <= 3 and not has_risky) else "both"
            self.assertEqual(mode, expected, f"seed {seed}: auto mode mismatch")

            rows = [f"row{r}{rng.pick(['', '\u2028', '\u2029', '\x0b', '\x0c'])}tail{seed}" for r in range(1 + rng.below(8))]
            eol = "\r\n" if rng.below(2) == 0 else "\n"
            joined = eol.join(rows) + (eol if rng.below(2) == 0 else "")
            self.assertEqual(review_api_types._split_lines(joined), rows, f"seed {seed}: unicode line split")

            base = f"crates/mod{seed % 7}"
            self.assertTrue(review_api_types._within(f"{base}/lib.rs", [base]))
            self.assertFalse(review_api_types._within(f"{base}_extra/lib.rs", [base]))

            sec = 1 + rng.below(120)
            ra = autoreview_api.retry_after(f"429 rate limited; retry-after: {sec}")
            if ra is not None:
                self.assertGreaterEqual(ra, 0.0)
            _ = autoreview_api.is_transient(SimpleNamespace(ok=False, error=f"status {rng.pick([429, 500, 502, 503, 401])}"))


if __name__ == "__main__":
    unittest.main()
