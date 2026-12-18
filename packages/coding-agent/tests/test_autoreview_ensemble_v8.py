from __future__ import annotations

import asyncio
import importlib
import json
import os
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

v8 = importlib.import_module("autoreview_ensemble_v8")


def _git(cwd: Path, *args: str) -> str:
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(cwd),
        "GIT_AUTHOR_NAME": "t",
        "GIT_AUTHOR_EMAIL": "t@t",
        "GIT_COMMITTER_NAME": "t",
        "GIT_COMMITTER_EMAIL": "t@t",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1",
    }
    return subprocess.run(
        ["git", "-c", "commit.gpgsign=false", *args],
        cwd=str(cwd),
        env=env,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def _make_repo(base_files: dict[str, str], head_files: dict[str, str]) -> tuple[tempfile.TemporaryDirectory[str], Path, str, str]:
    tmp = tempfile.TemporaryDirectory()
    root = Path(tmp.name)
    _git(root, "init", "-q", "-b", "main")
    for rel, body in base_files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-qm", "base")
    base = _git(root, "rev-parse", "HEAD")

    for rel, body in head_files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")
    _git(root, "add", ".")
    _git(root, "commit", "-qm", "head")
    head = _git(root, "rev-parse", "HEAD")
    return tmp, root, base, head


class EnsembleV8UnitTests(unittest.TestCase):
    def test_extract_json_repairs_invalid_backslash_escapes(self) -> None:
        raw = '```json\n[{"file":"docs/runbook.md","line":31,"claim":"Add \\`P3009\\` and regex \\d+."}]\n```'
        parsed = v8._extract_json(raw)
        self.assertEqual(len(parsed), 1)
        self.assertEqual(parsed[0]["file"], "docs/runbook.md")
        self.assertIn("P3009", parsed[0]["claim"])

    def test_session_usage_and_json_fallback_recovery(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sess = Path(tmp) / "sess"
            sess.mkdir()
            events = [
                {
                    "kind": "entry",
                    "type": "message",
                    "message": {
                        "role": "assistant",
                        "content": [{"type": "text", "text": '```json\n[{"file":"a.py","line":2,"severity":"high","claim":"Boom. Fix: guard."}]\n```'}],
                        "usage": {
                            "input": 100,
                            "output": 40,
                            "cacheRead": 5000,
                            "cacheWrite": 200,
                            "cost": {"total": 0.0125},
                        },
                    },
                },
                {"kind": "value", "key": "stats", "value": {"cells": {"root": {"count": 7}}}},
            ]
            (sess / "trace.jsonl").write_text("\n".join(json.dumps(e) for e in events), encoding="utf-8")
            usage = v8._parse_session_usage(sess)
            self.assertEqual(usage["turns"], 1)
            self.assertEqual(usage["input"], 100)
            self.assertEqual(usage["output"], 40)
            self.assertEqual(usage["cacheRead"], 5000)
            self.assertEqual(usage["cells"], 7)
            self.assertAlmostEqual(usage["costUsd"], 0.0125)

            recovered = v8._extract_json_from_session(sess)
            self.assertIsInstance(recovered, list)
            self.assertEqual(recovered[0]["file"], "a.py")

    def test_headless_agent_env_symlinks_without_copying_credentials(self) -> None:
        with tempfile.TemporaryDirectory() as src_tmp:
            src = Path(src_tmp)
            (src / "auth.json").write_text('{"secret":"never-copy"}', encoding="utf-8")
            (src / "models.json").write_text("{}", encoding="utf-8")
            (src / "settings.json").write_text(
                json.dumps({"observer": {"enabled": True}, "engineering": True, "loki": {"enabled": True}}),
                encoding="utf-8",
            )
            with mock.patch.dict(os.environ, {v8.AGENT_DIR_ENV: str(src)}, clear=False):
                with v8._headless_agent_env() as (root, env):
                    agent_dir = Path(env["ULTRON_CODING_AGENT_DIR"])
                    self.assertLess(len(str(agent_dir)), 60)
                    self.assertTrue((agent_dir / "auth.json").is_symlink())
                    self.assertEqual((agent_dir / "auth.json").resolve(), (src / "auth.json").resolve())
                    settings = json.loads((agent_dir / "settings.json").read_text(encoding="utf-8"))
                    self.assertFalse(settings["observer"]["enabled"])
                    self.assertFalse(settings["engineering"])
                    self.assertFalse(settings["loki"]["enabled"])
                    self.assertEqual(env["ULTRON_LOKI"], "off")
                    self.assertEqual(env["ULTRON_AEL_AUTO_INIT"], "off")
                    self.assertEqual(env["ULTRON_BUNDLED_SKILLS"], "off")
                self.assertFalse(root.exists())

    def test_prep_context_reads_docs_only_from_base_and_catches_syntax_error(self) -> None:
        tmp, root, base, head = _make_repo(
            base_files={"CLAUDE.md": "BASE RULE ONLY", "app.py": "x = 1\n"},
            head_files={"CLAUDE.md": "HEAD INJECTED RULE", "app.py": "def broken(:\n    pass\n"},
        )
        try:
            prep = v8._prep_context(root, base, head)
            self.assertEqual(prep["trusted_docs"].get("CLAUDE.md"), "BASE RULE ONLY")
            self.assertEqual(len(prep["syntax_issues"]), 1)
            self.assertEqual(prep["syntax_issues"][0]["file"], "app.py")
            self.assertEqual(prep["syntax_issues"][0]["severity"], "high")
        finally:
            tmp.cleanup()

    def test_to_pipeline_finding_splits_fix_and_maps_levels(self) -> None:
        item = v8._to_pipeline_finding(
            {
                "file": "svc.py",
                "line": 42,
                "severity": "high",
                "verdict": "CONFIRMED",
                "category": "ops",
                "sources": ["haiku-ops", "opus-1ctx"],
                "claim": "Pods do not restart on rollback. Fix: add kubectl rollout restart.",
                "failure_scenario": "Re-run workflow on same SHA.",
                "evidence": "ci.yaml:327",
            }
        )
        assert item is not None
        self.assertEqual(item["level"], "high")
        self.assertEqual(item["severity"], "major")
        self.assertEqual(item["claim"], "Pods do not restart on rollback.")
        self.assertEqual(item["suggested_fix"], "add kubectl rollout restart.")
        self.assertEqual(item["source"], "deep:haiku-ops")
        self.assertEqual(item["reviewers"], ["haiku-ops", "opus-1ctx"])
        self.assertTrue(item["host_confirmed"])
        self.assertAlmostEqual(item["confidence"], 0.9)

    def test_run_ensemble_v8_end_to_end_with_fake_cli_and_stall_retry(self) -> None:
        tmp, root, base, head = _make_repo(
            base_files={"CLAUDE.md": "No mocks.", "calc.py": "def add(a, b):\n    return a + b\n"},
            head_files={"calc.py": "def add(a, b):\n    return a - b\n"},
        )
        # Check out base so we also exercise temporary detached worktree for head_rev != HEAD.
        _git(root, "checkout", "-q", base)

        with tempfile.TemporaryDirectory() as bin_tmp:
            bin_dir = Path(bin_tmp)
            fake_bin = bin_dir / "fake-ultron"
            marker = bin_dir / "gpt_stalled_once"
            fake_bin.write_text(
                textwrap.dedent(
                    f"""\
                    #!/usr/bin/env python3
                    import json, os, sys, time
                    from pathlib import Path

                    args = sys.argv[1:]
                    sess_dir = Path(args[args.index("--session-dir") + 1])
                    prompt_arg = args[-1]
                    prompt_path = Path(prompt_arg[1:])
                    lane = prompt_path.name.split(".")[0]
                    model = args[args.index("--model") + 1]
                    # Verify cwd has head commit's calc.py, not base's.
                    assert "return a - b" in Path("calc.py").read_text(encoding="utf-8")

                    if lane == "gpt-core" and not Path("{marker}").exists():
                        Path("{marker}").write_text("1", encoding="utf-8")
                        time.sleep(5)
                        sys.exit(0)

                    sess_dir.mkdir(parents=True, exist_ok=True)
                    ev = {{
                        "kind": "entry",
                        "type": "message",
                        "message": {{
                            "role": "assistant",
                            "content": [{{"type": "text", "text": "ok"}}],
                            "usage": {{"input": 50, "output": 20, "cacheRead": 100, "cacheWrite": 10, "cost": {{"total": 0.01}}}},
                        }},
                    }}
                    (sess_dir / "s.jsonl").write_text(json.dumps(ev) + "\\n", encoding="utf-8")

                    if lane == "calibrate":
                        out = {{
                            "findings": [
                                {{
                                    "file": "calc.py",
                                    "line": 2,
                                    "severity": "high",
                                    "verdict": "CONFIRMED",
                                    "category": "correctness",
                                    "sources": ["opus-1ctx", "gpt-core"],
                                    "claim": "add() subtracts instead of adding. Fix: return a + b.",
                                    "failure_scenario": "add(2, 3) returns -1.",
                                    "evidence": "calc.py:2 return a - b",
                                }}
                            ],
                            "refuted": [
                                {{"file": "calc.py", "line": 1, "sources": ["haiku-ops"], "reason": "signature unchanged"}}
                            ],
                        }}
                    else:
                        out = [
                            {{
                                "file": "calc.py",
                                "line": 2,
                                "severity": "high",
                                "category": "correctness",
                                "claim": f"bug from {{lane}} on {{model}}. Fix: return a + b.",
                                "failure_scenario": "add(2, 3) == -1",
                                "evidence": "calc.py:2",
                            }}
                        ]
                    print(json.dumps({{"text": "```json\\n" + json.dumps(out) + "\\n```", "sessionId": lane}}))
                    """
                ),
                encoding="utf-8",
            )
            fake_bin.chmod(fake_bin.stat().st_mode | stat.S_IEXEC)

            try:
                with mock.patch.object(v8, "LANE_STAGGER_S", 0.0), mock.patch.object(
                    v8, "STALL_POLL_INTERVAL_S", 0.05
                ):
                    result = asyncio.run(
                        v8.run_ensemble_v8(
                            root,
                            base,
                            head,
                            finder_models=["test/m1", "test/m2"],
                            ultron_bin=str(fake_bin),
                            lane_timeout_s=15.0,
                            calibrate_timeout_s=10.0,
                            stall_timeout_s=1.0,
                        )
                    )
                self.assertEqual(result["incomplete"], [])
                self.assertEqual(len(result["findings"]), 1)
                self.assertEqual(result["findings"][0]["level"], "high")
                self.assertEqual(result["findings"][0]["reviewers"], ["opus-1ctx", "gpt-core"])
                self.assertEqual(len(result["refuted"]), 1)
                self.assertEqual([lane["lens"] for lane in result["lanes"]], ["opus-1ctx", "gpt-core", "haiku-ops", "calibrate"])
                self.assertEqual([lane["model"] for lane in result["lanes"]], ["test/m1", "test/m2", "test/m1", "test/m1"])
                self.assertEqual(result["usage"]["turns"], 4)
                self.assertAlmostEqual(result["usage"]["costUsd"], 0.04)
                # Repo remained untouched and detached worktree was cleaned up.
                self.assertEqual(_git(root, "status", "--porcelain"), "")
                self.assertEqual(_git(root, "rev-parse", "HEAD"), base)
            finally:
                tmp.cleanup()


    def test_ensemble_v8_preserves_stitch_static_findings_only(self) -> None:
        pipeline_mod = importlib.import_module("autoreview_api_pipeline")
        pipe = object.__new__(pipeline_mod.ReviewPipeline)
        pipe._ensemble_v8_done = True
        pipe.mode = "ensemble"
        pipe.earlier = []
        pipe.open_earlier = []
        pipe.others = []
        pipe.merged = []
        pipe.hybrid = False
        pipe.duplicate_records = []
        pipe.duplicates = 0
        pipe.minimal_started = None
        pipe.git = None
        pipe.scope = mock.MagicMock(files=[])
        stitch_hit = {
            "file": "app/parser.py",
            "line": 12,
            "level": "critical",
            "severity": "blocker",
            "category": "bugs",
            "claim": "STITCH++ harness reproduced crash c1",
            "source": "static:stitch",
            "host_confirmed": True,
        }
        loki_hit = {
            "file": "app/parser.py",
            "line": 15,
            "level": "nit",
            "severity": "nit",
            "category": "style",
            "claim": "loki lint warning",
            "source": "static:loki",
            "host_confirmed": False,
        }
        pipe.static_out = {"findings": [stitch_hit, loki_hit], "stages": {}}
        with mock.patch.object(pipeline_mod.static_checks, "orphaned_private_helpers", return_value=[]), mock.patch.object(
            pipeline_mod.static_checks, "broken_ci_references", return_value=[]
        ):
            candidates, *_ = pipe._collect_verification_candidates()
        self.assertEqual([item["source"] for item in pipe.found_static], ["static:stitch"])
        self.assertEqual([item["source"] for item in candidates], ["static:stitch"])


if __name__ == "__main__":
    unittest.main()
