from __future__ import annotations

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"


def _load_pstack_verify() -> Any:
    spec = importlib.util.spec_from_file_location("pstack_verify", RLM_SRC / "pstack_verify.py")
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


pstack_verify = _load_pstack_verify()


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        check=True,
        capture_output=True,
        text=True,
    )
    return proc.stdout.strip()


def _init_repo(repo: Path) -> str:
    repo.mkdir(parents=True, exist_ok=True)
    _git(repo, "init")
    _git(repo, "config", "user.email", "test@example.com")
    _git(repo, "config", "user.name", "Test")
    (repo / "file.txt").write_text("v1\n", encoding="utf-8")
    _git(repo, "add", "file.txt")
    _git(repo, "commit", "-m", "init")
    return _git(repo, "rev-parse", "HEAD")


class PstackVerifyRegressionTests(unittest.TestCase):
    def test_write_verifier_receipt_refuses_moved_head_toctou(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            head_v1 = _init_repo(repo)

            (repo / "file.txt").write_text("v2\n", encoding="utf-8")
            _git(repo, "add", "file.txt")
            _git(repo, "commit", "-m", "advance")
            head_v2 = _git(repo, "rev-parse", "HEAD")

            with self.assertRaisesRegex(RuntimeError, "moved during verification"):
                pstack_verify.write_verifier_receipt(
                    verdict="PASS",
                    evidence="checked v1",
                    model_name="verifier/model",
                    target_dir=repo,
                    ref="HEAD",
                    expected_head=head_v1,
                )

            self.assertFalse(pstack_verify.check_verifier_receipt(repo, "HEAD")["ok"])

            receipt = pstack_verify.write_verifier_receipt(
                verdict="PASS",
                evidence="checked v2",
                model_name="verifier/model",
                target_dir=repo,
                ref="HEAD",
                expected_head=head_v2,
            )
            self.assertEqual(receipt["head"], head_v2)
            self.assertTrue(pstack_verify.check_verifier_receipt(repo, "HEAD")["ok"])

    def test_require_merge_verifiers_fails_closed_on_unresolved_handles(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            parent = root / "parent"
            _init_repo(parent)
            pstack_verify.write_verifier_receipt(
                verdict="PASS",
                evidence="parent verified",
                model_name="verifier/model",
                target_dir=parent,
            )
            self.assertTrue(pstack_verify.check_verifier_receipt(parent, "HEAD")["ok"])

            class _DummySpawnHandle:
                id = "child-1"

            for bad_item in (_DummySpawnHandle(), "child-1", {"id": "child-1"}):
                with self.assertRaisesRegex(
                    RuntimeError,
                    "unresolved merge item without worktree metadata",
                ):
                    pstack_verify.require_merge_verifiers([bad_item], parent)

            child = root / "child"
            child_head = _init_repo(child)
            child_item = {"id": "child-1", "worktree": {"path": str(child), "commit": child_head}}

            with self.assertRaisesRegex(RuntimeError, "missing verifier receipt"):
                pstack_verify.require_merge_verifiers([child_item], parent)

            pstack_verify.write_verifier_receipt(
                verdict="PASS",
                evidence="child verified",
                model_name="verifier/model",
                target_dir=child,
                expected_head=child_head,
            )
            pstack_verify.require_merge_verifiers([child_item], parent)


if __name__ == "__main__":
    unittest.main()
