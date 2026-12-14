"""Review engine gaps: conventions cap and CI workflow references to removed files."""

from __future__ import annotations

import importlib
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

autoreview_api = importlib.import_module("autoreview_api")
autoreview_static = importlib.import_module("autoreview_static")
review_api_inventories = importlib.import_module("review_api_inventories")
review_api_types = importlib.import_module("review_api_types")
review_api_diff = importlib.import_module("review_api_diff")
review_prompts = importlib.import_module("review_prompts")
autoreview_compiled_plan = importlib.import_module("autoreview_compiled_plan")
autoreview_deep_brief = importlib.import_module("autoreview_deep_brief")
autoreview_deep_investigate = importlib.import_module("autoreview_deep_investigate")
autoreview_deep_repo = importlib.import_module("autoreview_deep_repo")

NEW_SHAPES = ("policy-test-coupling", "iac-iam-wiring", "runtime-lockfile-skew", "audit-completeness",
              "rolling-deploy-compat")
PR_GAP_SHAPES = ("dependency-api-break", "deploy-env-isolation", "llm-prompt-guardrails")


def _git(repo: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-c", "user.name=t", "-c", "user.email=t@t", *args],
        cwd=repo, check=True, capture_output=True, text=True,
    ).stdout.strip()


def _commit(repo: Path, files: dict[str, str | None]) -> str:
    for rel, text in files.items():
        path = repo / rel
        if text is None:
            _git(repo, "rm", "-q", rel)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    _git(repo, "add", "-A")
    _git(repo, "commit", "-qm", "c")
    return _git(repo, "rev-parse", "HEAD")


class _Repo:
    def __init__(self, base_files: dict[str, str | None]) -> None:
        self._dir = tempfile.TemporaryDirectory()
        self.path = Path(self._dir.name)
        _git(self.path, "init", "-q", "-b", "main")
        self.base = _commit(self.path, base_files)

    def scope(self, head_files: dict[str, str | None], *, rename: tuple[str, str] | None = None) -> tuple[Any, Any]:
        if rename:
            _git(self.path, "mv", *rename)
        head = _commit(self.path, head_files)
        scope, git, _ = autoreview_api._scope({"repoDir": str(self.path), "base": self.base, "head": head}, None)
        return scope, git

    def close(self) -> None:
        self._dir.cleanup()


WORKFLOW = """name: ci
on: [push]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - run: pytest tests/test_foo.py
      - run: python scripts/build.py --out=dist
"""


class ConventionsCapTest(unittest.TestCase):
    def test_caps_rendered_conventions_and_keeps_closest_ancestor_first(self) -> None:
        limit = review_api_types.CONVENTIONS_CHARS
        self.assertEqual(limit, 48_000, "the cap must keep conventions well under agy's 150 KB prompt limit")
        repo = _Repo({
            "AGENTS.md": "root rule\n" * 6_000,
            "pkg/AGENTS.md": "pkg rule\n" * 3_000,
            "pkg/mod.py": "x = 1\n",
        })
        self.addCleanup(repo.close)
        scope, git = repo.scope({"pkg/mod.py": "x = 2\n"})

        inventory, notes = review_api_inventories.conventions_inventory(git, scope)

        blocks = inventory["pkg/mod.py"]
        self.assertLessEqual(sum(len(block) for block in blocks), limit, "rendered conventions exceed the cap")
        self.assertTrue(blocks[0].startswith("=== Conventions (pkg/AGENTS.md) ==="), "closest ancestor must come first")
        pkg_doc = ("pkg rule\n" * 3_000).strip()
        self.assertTrue(blocks[0].endswith(pkg_doc), "the closest ancestor doc must be kept whole")
        self.assertTrue(blocks[1].endswith("…"), "the farther ancestor doc is the one truncated")
        self.assertTrue(any("AGENTS.md (truncated)" in note for note in notes), f"truncation must be noted: {notes}")


class BrokenCiReferencesTest(unittest.TestCase):
    def _found(self, base: dict[str, str | None], head: dict[str, str | None], **kw: Any) -> list[dict[str, Any]]:
        repo = _Repo(base)
        self.addCleanup(repo.close)
        scope, git = repo.scope(head, **kw)
        return autoreview_static.broken_ci_references(git, scope)

    def test_deleted_test_file_referenced_by_workflow_is_flagged(self) -> None:
        found = self._found(
            {".github/workflows/ci.yml": WORKFLOW, "tests/test_foo.py": "def test(): pass\n", "scripts/build.py": ""},
            {"tests/test_foo.py": None},
        )
        self.assertEqual(
            [(f["file"], f["line"], f["level"], f["source"], f["host_confirmed"]) for f in found],
            [(".github/workflows/ci.yml", 7, "high", "static:ci-references", True)],
        )
        self.assertIn("tests/test_foo.py", found[0]["claim"])

    def test_renamed_file_still_referenced_by_old_path_is_flagged(self) -> None:
        found = self._found(
            {".github/workflows/ci.yaml": WORKFLOW, "tests/test_foo.py": "", "scripts/build.py": "print(1)\n"},
            {},
            rename=("scripts/build.py", "scripts/make.py"),
        )
        self.assertEqual([(f["file"], f["line"]) for f in found], [(".github/workflows/ci.yaml", 8)])
        self.assertIn("scripts/build.py", found[0]["claim"])

    def test_unreferenced_or_substring_only_deletion_is_not_flagged(self) -> None:
        workflow = WORKFLOW.replace("tests/test_foo.py", "tests/test_foo.py.bak mytests/test_foo.pyc")
        found = self._found(
            {
                ".github/workflows/ci.yml": workflow,
                "tests/test_foo.py": "",
                "tests/test_foo.py.bak": "",
                "other/unused.py": "",
                "scripts/build.py": "",
            },
            {"tests/test_foo.py": None, "other/unused.py": None},
        )
        self.assertEqual(found, [])


class NewCheckShapesTest(unittest.TestCase):
    def test_each_new_shape_is_catalogued_triggered_and_owned_by_a_running_lens(self) -> None:
        catalogue = {shape["key"] for shape in review_prompts.CHECK_CATALOGUE}
        for key in NEW_SHAPES + PR_GAP_SHAPES:
            self.assertIn(key, catalogue, f"{key} missing from CHECK_CATALOGUE")
            self.assertIn(key, review_prompts.TRIGGERED_SHAPES, f"{key} missing from TRIGGERED_SHAPES")
            self.assertIn(
                autoreview_deep_investigate.SHAPE_LENS.get(key), review_prompts.DEEP_LENSES,
                f"{key} must map to a real investigator lens",
            )

    def test_tightened_shapes_name_their_new_failure_modes(self) -> None:
        by_key = {shape["key"]: shape["when"] + shape["how"] for shape in review_prompts.CHECK_CATALOGUE}
        for key, phrases in (
            ("runtime-lockfile-skew", ("multi-stage", "COPY")),
            ("migration-safety", ("down_revision", "NULL")),
            ("iac-iam-wiring", ("Deny", "Decrypt*", "`||`")),
        ):
            for phrase in phrases:
                self.assertIn(phrase, by_key[key], f"{key} does not mention {phrase}")

    def test_test_asserts_behaviour_demands_a_one_line_mutation(self) -> None:
        shape = next(s for s in review_prompts.CHECK_CATALOGUE if s["key"] == "test-asserts-behaviour")
        self.assertIn("if False", shape["how"])

    def test_offline_probe_guidance_reaches_investigators_and_verifiers(self) -> None:
        self.assertIn("python3 -c", review_prompts.deep_task("inputs"))
        self.assertIn("python3 -c", review_prompts.DEEP_VERIFY_BRIEF)


class CompiledPlanTriggersTest(unittest.TestCase):
    def _triggered(self, base: dict[str, str | None], head: dict[str, str | None]) -> dict[str, str]:
        repo = _Repo(base)
        self.addCleanup(repo.close)
        sha = _commit(repo.path, head)
        files = review_api_diff.parse_diff(_git(repo.path, "diff", repo.base, sha))
        brief = type("Brief", (), {"extracted": {}, "text": ""})()
        return {item["name"]: item["text"] for item in autoreview_compiled_plan.shape_items(brief, files)}

    def test_infra_dto_audit_and_path_changes_trigger_the_new_shapes(self) -> None:
        names = self._triggered(
            {"README.md": "x\n"},
            {
                "Dockerfile": "FROM python:3.12-slim\nWORKDIR /app\n",
                "infra/main.tf": 'resource "aws_iam_role" "r" {}\n',
                "src/users/create-user.dto.ts": "export class CreateUserDto { email!: string }\n",
                "src/audit/events.py": "def record(event):\n    siem.emit(event)\n",
                "src/paths.py": "from pathlib import Path\nROOT = Path(__file__).resolve().parents[4]\n",
            },
        )
        for key in NEW_SHAPES:
            self.assertIn(key, names, f"{key} did not trigger; got {sorted(names)}")

    def test_path_traversal_alone_triggers_runtime_skew(self) -> None:
        names = self._triggered(
            {"src/paths.py": "ROOT = None\n"},
            {"src/paths.py": "from pathlib import Path\nROOT = Path(__file__).resolve().parents[4]\n"},
        )
        self.assertIn("runtime-lockfile-skew", names)

    def test_dependency_deploy_and_llm_changes_trigger_their_shapes(self) -> None:
        for path, key in (
            ("pyproject.toml", "dependency-api-break"),
            (".github/workflows/backend-production-ci.yaml", "deploy-env-isolation"),
            ("ml/services/rag_service.py", "llm-prompt-guardrails"),
        ):
            names = self._triggered({"README.md": "x\n"}, {path: "version = 2\n"})
            self.assertIn(key, names, f"{path} did not trigger {key}; got {sorted(names)}")

    def test_plain_code_change_triggers_none_of_the_new_shapes(self) -> None:
        names = self._triggered({"src/platform/transform.py": "x = 1\n"}, {"src/platform/transform.py": "x = 2\n"})
        self.assertEqual([key for key in NEW_SHAPES + PR_GAP_SHAPES if key in names], [])


class PolicyTestSectionsTest(unittest.TestCase):
    def test_dockerfile_change_surfaces_the_hardening_test(self) -> None:
        repo = _Repo({
            "Dockerfile": "FROM python:3.12\n",
            "tests/unit/test_container_hardening.py": "def test_user():\n    assert 'USER app' in open('Dockerfile').read()\n",
            "tests/unit/test_other.py": "def test(): pass\n",
        })
        self.addCleanup(repo.close)
        sha = _commit(repo.path, {"Dockerfile": "FROM python:3.13\n"})
        files = review_api_diff.parse_diff(_git(repo.path, "diff", repo.base, sha))

        sections = autoreview_deep_brief._collect_policy_test_sections(
            autoreview_deep_repo.Repo(str(repo.path), sha), files
        )

        self.assertEqual(len(sections), 1, sections)
        self.assertIn("tests/unit/test_container_hardening.py", sections[0])
        self.assertNotIn("test_other.py", sections[0])


if __name__ == "__main__":
    unittest.main()
