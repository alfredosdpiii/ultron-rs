"""/review finder prompts cover the wave 2 and wave 3 review gaps without new reviewer keys."""

from __future__ import annotations

import importlib
import sys
import unittest
from pathlib import Path

RLM_SRC = Path(__file__).resolve().parents[1] / "src" / "ultron" / "rlm"
if str(RLM_SRC) not in sys.path:
    sys.path.insert(0, str(RLM_SRC))

review_prompts = importlib.import_module("review_prompts")

EXPECTED = {
    "bugs": ("three-valued", "NULL", "down_revision", "CONCURRENTLY", "lock_timeout", "NOT VALID"),
    "security": ("Send*", "Decrypt*", "Invoke*", "cross-account", "SIEM", "PII"),
    "arch": ("major-version", "multi-stage Dockerfile", "COPY", "staging/prod", "secret", "grep -c",
             "HCL", "||", "rolling deploy"),
    "tests": ("mutation",),
    "ai": ("cached", "fast-path", "guardrail"),
}


class SelfReviewGapsTest(unittest.TestCase):
    def test_reviewer_keys_unchanged(self) -> None:
        self.assertEqual(list(review_prompts.REVIEWERS), ["bugs", "security", "arch", "tests", "ai"])

    def test_finder_tasks_cover_gaps(self) -> None:
        for key, needles in EXPECTED.items():
            task = review_prompts.finder_task(review_prompts.REVIEWERS[key])
            for needle in needles:
                with self.subTest(reviewer=key, needle=needle):
                    self.assertIn(needle, task, f"{key} finder prompt lacks {needle!r}")

    def test_mutation_question_is_in_cannot_fail_bullet(self) -> None:
        bullet = next(item for item in review_prompts.REVIEWERS["tests"].checklist
                      if item.startswith("Assertions that cannot fail"))
        self.assertIn("mutation", bullet, "the mutation question must tighten the cannot-fail bullet")


if __name__ == "__main__":
    unittest.main()
