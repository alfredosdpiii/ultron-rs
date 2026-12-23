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

    def test_summarize_verify_swarm_unwraps_nested_host_verdict_envelope(self) -> None:
        collected = [
            {
                "id": "lane-gates",
                "result": {
                    "status": "succeeded",
                    "value": "all green",
                    "verdict": {
                        "status": "passed",
                        "summary": "build, lint, and tests passed",
                        "evidence": ["cargo nextest: exit 0, 42 passed"],
                        "outputs": {"countersign_required": False, "countersign_reasons": []},
                        "left": [],
                    },
                    "check": {"outcome": "verified"},
                },
            },
            {
                "id": "lane-fuzz",
                "result": {
                    "status": "succeeded",
                    "value": "fuzz clean",
                    "verdict": {
                        "status": "passed",
                        "summary": "stitch and formal checks green",
                        "evidence": ["stitch probe --secs 30: exit 0"],
                        "outputs": {
                            "stitch_status": "passed",
                            "formal_status": "in sync",
                            "bombadil_status": "not-applicable",
                        },
                        "left": ["follow-up nit"],
                    },
                    "check": {"outcome": "verified"},
                },
            },
        ]
        summary = pstack_verify.summarize_verify_swarm(collected)
        self.assertEqual(summary["verdict"], "PASS+NOTES")
        self.assertEqual(summary["stitch_status"], "passed")
        self.assertEqual(summary["formal_status"], "in sync")
        self.assertEqual(summary["bombadil_status"], "not-applicable")
        self.assertFalse(summary["countersign_needed"])
        self.assertEqual([lane["status"] for lane in summary["lanes"]], ["passed", "passed"])
        self.assertEqual([lane["evidenceCount"] for lane in summary["lanes"]], [1, 1])
        self.assertIn("build, lint, and tests passed", summary["evidence"])

        # Without notes -> PASS
        collected[1]["result"]["verdict"]["left"] = []
        self.assertEqual(pstack_verify.summarize_verify_swarm(collected)["verdict"], "PASS")

    def test_summarize_verify_swarm_fails_closed_on_missing_or_contradicted_verdict(self) -> None:
        self.assertEqual(pstack_verify.summarize_verify_swarm([])["verdict"], "FAIL")

        missing_verdict = [
            {
                "id": "lane-1",
                "result": {"status": "succeeded", "value": "forgot rlm.finish", "verdict": None},
            }
        ]
        res_missing = pstack_verify.summarize_verify_swarm(missing_verdict)
        self.assertEqual(res_missing["verdict"], "FAIL")
        self.assertIn("did not call rlm.finish", res_missing["lanes"][0]["summary"])

        contradicted = [
            {
                "id": "lane-2",
                "result": {
                    "status": "succeeded",
                    "value": "ok",
                    "verdict": {
                        "status": "passed",
                        "summary": "claimed pass",
                        "evidence": ["pytest: exit 0"],
                        "outputs": {},
                    },
                    "check": {"outcome": "contradicted"},
                },
            }
        ]
        res_contra = pstack_verify.summarize_verify_swarm(contradicted)
        self.assertEqual(res_contra["verdict"], "FAIL")
        self.assertEqual(res_contra["lanes"][0]["status"], "failed")

    def test_verify_swarm_polls_results_under_host_waits_mode(self) -> None:
        import asyncio
        import sys

        if str(RLM_SRC) not in sys.path:
            sys.path.insert(0, str(RLM_SRC))
        runtime_mod = importlib.import_module("runtime")

        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            _init_repo(repo)

            class _HostWaitsRlm(runtime_mod.RLMNamespace):
                def __init__(self) -> None:
                    self.spawned: list[str] = []
                    self.polls = 0

                async def spawn(self, prompt: str, **kwargs: Any) -> Any:
                    cid = f"child-{len(self.spawned) + 1}"
                    self.spawned.append(cid)
                    return runtime_mod.SpawnHandle(rlm_child_id=cid, name=kwargs["name"], session_dir="", model="verifier/model", timeout_ms=kwargs["timeout_ms"], parent_branch_anchor="")

                async def collect(self, selectors: Any = None, timeout_ms: int = 0) -> list[dict[str, Any]]:
                    raise RuntimeError("rlm.collect: 4 subagent(s) still running. The host waits for them.")

                async def results(self, selectors: Any = None) -> dict[str, Any]:
                    self.polls += 1
                    if self.polls == 1:
                        return {"results": [], "running": list(self.spawned)}
                    return {
                        "results": [
                            {
                                "id": cid,
                                "result": {
                                    "status": "succeeded",
                                    "value": f"{cid} ok",
                                    "verdict": {
                                        "status": "passed",
                                        "summary": f"{cid} verified",
                                        "evidence": [f"{cid}: exit 0"],
                                        "outputs": {},
                                        "left": [],
                                    },
                                    "check": {"outcome": "verified"},
                                },
                            }
                            for cid in self.spawned
                        ],
                        "running": [],
                    }

            rlm = _HostWaitsRlm()
            orig_collect = rlm._collect_swarm_handles

            async def _fast_collect(handles: list[Any], *, timeout_ms: int) -> list[dict[str, Any]]:
                return await orig_collect(handles, timeout_ms=timeout_ms, poll_s=0.01)

            rlm._collect_swarm_handles = _fast_collect  # type: ignore[method-assign]
            summary = asyncio.run(rlm.verify_swarm(target="HEAD", cwd=repo, write_receipt=True))

            self.assertEqual(rlm.polls, 2)
            self.assertEqual(summary["verdict"], "PASS")
            self.assertEqual(len(summary["lanes"]), 4)
            self.assertTrue(pstack_verify.check_verifier_receipt(repo, "HEAD")["ok"])

    def test_verify_fuzz_formal_lane_wires_language_matched_formal_tools(self) -> None:
        lanes = dict(pstack_verify.verify_swarm_lane_specs("HEAD", Path("/repo"), None, []))
        brief = lanes["verify-fuzz-formal"]
        for needle in ("tla-py", "tla-ts", "lynx", "ultron verify formal", "*.tla.py"):
            self.assertIn(needle, brief)


if __name__ == "__main__":
    unittest.main()
