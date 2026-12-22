from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[3] / "scripts" / "autoreview_replay.py"
spec = importlib.util.spec_from_file_location("autoreview_replay", SCRIPT)
assert spec is not None and spec.loader is not None
replay = importlib.util.module_from_spec(spec)
sys.modules["autoreview_replay"] = replay
spec.loader.exec_module(replay)

FIX = "Claim the row with updateMany before posting, then record the handle."
LONG = "long text " * 400
DETAIL_FIELDS = {
    "id",
    "location",
    "severity",
    "claim",
    "scenario",
    "why",
    "evidence",
    "fix",
}
XMP_FINDING = {
    "file": "a.ts",
    "line": 3,
    "body": "[medium] Handle is lost when two sends race. " + LONG,
}
OLD_FINDING = {"file": "b.ts", "line": 9, "body": "Old body text"}
FABLE_FINDING = {
    "file": "a.ts",
    "line": 4,
    "severity": "pre_existing",
    "summary": "Summary text",
    "failure_scenario": "Scenario text",
}
DATASET = [
    {
        "pr": 7,
        "title": "Demo change",
        "xmpuspus": [XMP_FINDING],
        "old_ultron": [OLD_FINDING],
        "claude_fable": [FABLE_FINDING],
    },
    {"pr": 8, "title": "Other", "xmpuspus": [], "old_ultron": [], "claude_fable": []},
]


def ensemble_finding(file: str, line: int, claim: str, **extra) -> dict:
    return {
        "file": file,
        "line": line,
        "severity": "major",
        "level": "high",
        "claim": claim,
        "why": f"why {claim}",
        "scenario": f"scenario {claim}",
        "evidence": f"{file}:{line} `code`",
        "suggestedFix": FIX,
        "source": "deep:core-opus",
        "verification": "confirmed",
        **extra,
    }


def finished_output(findings: list[dict]) -> str:
    noise = json.dumps({"findings": "not a list", "note": "earlier object"})
    report = json.dumps({"verdict": "x", "findings": findings})
    return f"2026-12-16T06:13:52.910Z engine ready\n{noise}\n{report}"


def judged(ids: list[str], reference: str | None) -> list[dict]:
    return [{"id": fid, "reference": reference} for fid in ids]


class ReplayCase(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        (self.tmp / "dataset.json").write_text(json.dumps(DATASET))
        self.ens = self.tmp / "ens"
        self.ens.mkdir()
        self.write_ensemble(
            7,
            [
                ensemble_finding("a.ts", 3, "Handle lost on race"),
                ensemble_finding("c.ts", 50, "Unrelated floor bug", suggestedFix=""),
            ],
        )
        self.write_ensemble(8, [])
        self.out = self.tmp / "out"

    def write_ensemble(self, pr: int, findings: list[dict]) -> None:
        (self.ens / f"{pr}.json").write_text(finished_output(findings))

    def build_args(self, *extra: str) -> list[str]:
        dataset, ens = self.tmp / "dataset.json", self.ens
        return [
            "build",
            "--dataset",
            str(dataset),
            "--ensemble",
            f"ens={ens}",
            "--out",
            str(self.out),
            *extra,
        ]

    def build(self, *extra: str) -> dict:
        with contextlib.redirect_stdout(io.StringIO()):
            replay.main(self.build_args(*extra))
        names = ("judge_input.json", "key.json", "manifest.json")
        return {name: json.loads((self.out / name).read_text()) for name in names}

    def findings(self, built: dict, pr: int = 7) -> list[dict]:
        prs = built["judge_input.json"]["prs"]
        return next(item for item in prs if item["pr"] == pr)["findings"]

    def claims(self, built: dict) -> set[str]:
        return {item["claim"] for item in self.findings(built)}

    def count_claims(self, built: dict, text: str) -> int:
        return sum(text in claim for claim in self.claims(built))

    def ids_by_arm(self, built: dict) -> dict[str, list[str]]:
        by_arm: dict[str, list[str]] = {}
        for fid, entry in built["key.json"]["findings"].items():
            by_arm.setdefault(entry["arm"], []).append(fid)
        return by_arm

    def ens_row(
        self, built: dict, labels: dict, matches: list[dict], pr: str = "7"
    ) -> dict:
        report = replay.score(built["key.json"], labels, [{"matches": matches}])
        return report["judges"][0]["prs"][pr]["ens"]

    def test_text_kept_whole(self):
        by_claim = {item["claim"]: item for item in self.findings(self.build())}
        xmp = next(
            item
            for claim, item in by_claim.items()
            if claim.startswith("Handle is lost")
        )
        self.assertTrue(
            xmp["claim"].endswith(LONG), "xmpuspus body must keep every character"
        )
        self.assertEqual(xmp["severity"], "medium")
        self.assertEqual(by_claim["Old body text"]["location"], "b.ts:9")
        fable = by_claim["Summary text"]
        self.assertEqual(
            (fable["scenario"], fable["severity"]), ("Scenario text", "pre_existing")
        )
        ens = by_claim["Handle lost on race"]
        self.assertEqual(
            (ens["why"], ens["scenario"]),
            ("why Handle lost on race", "scenario Handle lost on race"),
        )
        self.assertEqual((ens["evidence"], ens["fix"]), ("a.ts:3 `code`", FIX))
        self.assertEqual((ens["location"], ens["severity"]), ("a.ts:3", "high"))

    def test_judge_input_is_blind(self):
        built = self.build()
        text = json.dumps(built["judge_input.json"])
        for leak in (
            "xmpuspus",
            "old_ultron",
            "claude_fable",
            "ens",
            "deep:core-opus",
            "confirmed",
        ):
            self.assertNotIn(leak, text, f"judge input leaks {leak}")
        for item in self.findings(built):
            self.assertEqual(set(item), DETAIL_FIELDS)
        key = built["key.json"]
        self.assertEqual(
            set(self.ids_by_arm(built)),
            {"xmpuspus", "old_ultron", "claude_fable", "ens"},
        )
        every_id = {
            item["id"]
            for pr in built["judge_input.json"]["prs"]
            for item in pr["findings"]
        }
        self.assertEqual(set(key["findings"]), every_id)

    def test_shuffle_follows_seed(self):
        first = [item["claim"] for item in self.findings(self.build())]
        again = [item["claim"] for item in self.findings(self.build())]
        self.assertEqual(first, again)
        orders = {
            tuple(
                item["claim"] for item in self.findings(self.build("--seed", str(seed)))
            )
            for seed in range(8)
        }
        self.assertGreater(len(orders), 1, "the seed must change the order")

    def test_manifest_counts_match(self):
        arm = self.build()["manifest.json"]["arms"]["ens"]
        expected = {
            "findings": 2,
            "claim": 2,
            "why": 2,
            "scenario": 2,
            "evidence": 2,
            "fix": 1,
        }
        self.assertEqual(arm["source"]["7"], expected)
        self.assertEqual(arm["payload"], arm["source"])
        self.assertEqual(arm["kind"], "finished")
        self.assertEqual(len(arm["sha256"]), 64)

    def test_lossy_build_fails(self):
        original = replay.judge_finding
        self.addCleanup(setattr, replay, "judge_finding", original)
        setattr(
            replay, "judge_finding", lambda finding: {**original(finding), "fix": ""}
        )
        with self.assertRaises(SystemExit):
            self.build()

    def test_no_findings_object_fails(self):
        (self.ens / "8.json").write_text("2026-12-16 engine ready\n")
        with self.assertRaises(SystemExit):
            self.build()

    def test_last_matching_line_wins(self):
        first = json.dumps({"findings": [ensemble_finding("a.ts", 1, "Stale claim")]})
        final = json.dumps({"findings": [ensemble_finding("a.ts", 3, "Final claim")]})
        (self.ens / "7.json").write_text(
            f"{first}\nengine log line\n{final}\n{{not json at all\n"
        )
        self.assertEqual(
            self.claims(self.build()) & {"Stale claim", "Final claim"}, {"Final claim"}
        )

    def test_pretty_archive_is_read_whole(self):
        report = {
            "verdict": "x",
            "findings": [ensemble_finding("a.ts", 3, "Pretty claim")],
        }
        (self.ens / "7.json").write_text(
            f"engine ready\n{json.dumps(report, indent=2)}\n"
        )
        self.assertIn("Pretty claim", self.claims(self.build()))

    def test_broken_final_object_is_an_error(self):
        earlier = {"findings": [ensemble_finding("a.ts", 1, "Earlier claim")]}
        truncated = '{"findings": [{"file": "a.ts", "cla'
        for broken in (truncated, '{"findings": [1, 2,]}'):
            with self.subTest(broken=broken):
                (self.ens / "7.json").write_text(f"{json.dumps(earlier)}\n{broken}\n")
                with self.assertRaises(SystemExit) as caught:
                    self.build()
                self.assertIn("malformed", str(caught.exception))

    def test_malformed_pretty_findings_fails(self):
        report = json.dumps(
            {"findings": [ensemble_finding("a.ts", 3, "Cut")]}, indent=2
        )
        (self.ens / "7.json").write_text(report[:-20])
        with self.assertRaises(SystemExit) as caught:
            self.build()
        self.assertIn("malformed", str(caught.exception))

    def test_malformed_judge_matches_fails(self):
        self.build()
        key = self.out / "key.json"
        judge = self.tmp / "judge.json"
        good = json.dumps({"matches": []})
        judge.write_text(f"{good}\n" + '{"matches": [{"id": "P7-F01", "refer')
        with self.assertRaises(SystemExit):
            replay.main(["score", "--key", str(key), "--judge", str(judge)])

    def test_no_common_pr_fails(self):
        with self.assertRaises(SystemExit):
            self.build("--pr", "999")

    def test_replay_curates(self):
        twin = "Handle lost when two sends race on one row"
        self.write_ensemble(
            7,
            [
                ensemble_finding("a.ts", 3, twin),
                ensemble_finding(
                    "a.ts",
                    5,
                    twin + " twice",
                    source="deep:core-openai",
                    level="medium",
                ),
            ],
        )
        self.assertEqual(self.count_claims(self.build(), "Handle lost"), 2)
        built = self.build("--replay")
        self.assertEqual(self.count_claims(built, "Handle lost"), 1)
        self.assertEqual(built["manifest.json"]["arms"]["ens"]["kind"], "replay")

    def test_replay_drops_lint_noise(self):
        noise = ensemble_finding(
            "a.ts", 3, "Function is complex", source="static:loki", level="low"
        )
        real = ensemble_finding("b.ts", 9, "Real lint defect", source="static:loki")
        self.write_ensemble(7, [noise, real])
        self.assertIn("Function is complex", self.claims(self.build()))
        replayed = self.claims(self.build("--replay"))
        self.assertNotIn("Function is complex", replayed)
        self.assertIn("Real lint defect", replayed)

    def two_judges(self, built: dict) -> list[dict]:
        ids = {item["claim"][:20]: item["id"] for item in self.findings(built)}
        xmp, fable, old = (
            ids["Handle is lost when "],
            ids["Summary text"],
            ids["Old body text"],
        )
        hit, miss = ids["Handle lost on race"], ids["Unrelated floor bug"]
        first = [(xmp, "R1"), (fable, "R1"), (hit, "R1"), (miss, "R2"), (old, None)]
        second = [(xmp, "R1"), (fable, "R9"), (hit, "R1"), (miss, None)]
        return [
            {"matches": [{"id": fid, "reference": ref} for fid, ref in pairs]}
            for pairs in (first, second)
        ]

    def test_metrics_follow_judge_matches(self):
        built = self.build()
        report = replay.score(
            built["key.json"], {"7": ["R1", "R2"]}, self.two_judges(built)
        )
        first, second = (judge["prs"]["7"] for judge in report["judges"])
        ens = first["ens"]
        self.assertEqual(
            (ens["findings"], ens["hits"], ens["roots"]), (2, 2, ["R1", "R2"])
        )
        self.assertEqual(
            (ens["precision"], ens["recall"], ens["unique"]), (1.0, 1.0, ["R2"])
        )
        self.assertEqual(ens["duplicates"], 0)

        xmp = first["xmpuspus"]
        self.assertEqual(
            (xmp["precision"], xmp["recall"], xmp["unique"]), (1.0, 0.5, [])
        )

        old = first["old_ultron"]
        self.assertEqual((old["hits"], old["precision"], old["recall"]), (0, 0.0, 0.0))

        fable = second["claude_fable"]
        self.assertEqual(
            (fable["hits"], fable["precision"], fable["recall"]), (0, 0.0, 0.0)
        )

        ens = second["ens"]
        self.assertEqual((ens["hits"], ens["unjudged"], ens["recall"]), (1, 0, 0.5))
        self.assertEqual(
            second["old_ultron"]["unjudged"], 1, "a skipped finding is unjudged"
        )
        self.assertIsNone(second["old_ultron"]["precision"])
        ens_recall = report["aggregate"]["ens"]["recall"]
        self.assertEqual(
            ens_recall, {"mean": 0.75, "min": 0.5, "max": 1.0, "judges": 2}
        )
        self.assertEqual(report["aggregate"]["old_ultron"]["precision"]["judges"], 1)

    def test_repeat_roots_are_duplicates(self):
        built = self.build()
        row = self.ens_row(
            built, {"7": ["R1"]}, judged(self.ids_by_arm(built)["ens"], "R1")
        )
        self.assertEqual(
            (row["hits"], row["roots"], row["duplicates"], row["recall"]),
            (2, ["R1"], 1, 1.0),
        )

    def test_no_labels_stay_null(self):
        built = self.build()
        fid = next(iter(built["key.json"]["findings"]))
        report = replay.score(built["key.json"], {}, [{"matches": judged([fid], "R1")}])
        for arms in report["judges"][0]["prs"].values():
            for row in arms.values():
                self.assertEqual(
                    (row["recall"], row["precision"], row["hits"]), (None, None, 0)
                )
        self.assertEqual(report["aggregate"]["ens"]["recall"]["judges"], 0)

    def test_empty_labeled_pr_is_zero(self):
        built = self.build()
        row = self.ens_row(built, {"8": ["R1"]}, [], pr="8")
        self.assertEqual(
            (row["findings"], row["recall"], row["precision"]), (0, 0.0, None)
        )
        report = replay.score(built["key.json"], {"8": ["R1"]}, [{"matches": []}])
        self.assertEqual(report["aggregate"]["ens"]["recall"]["mean"], 0.0)

    def test_unique_needs_judged_peers(self):
        built = self.build()
        ens_ids = self.ids_by_arm(built)["ens"]
        partial = self.ens_row(built, {"7": ["R1"]}, judged(ens_ids, "R1"))
        self.assertIsNone(
            partial["unique"], "peers were never judged, so uniqueness is unknown"
        )
        every_peer = [
            fid
            for arm, ids in self.ids_by_arm(built).items()
            if arm != "ens"
            for fid in ids
        ]
        full = self.ens_row(
            built, {"7": ["R1"]}, judged(ens_ids, "R1") + judged(every_peer, None)
        )
        self.assertEqual(full["unique"], ["R1"])

    def test_bad_judged_ids_fail(self):
        built = self.build()
        fid = next(iter(built["key.json"]["findings"]))
        with self.assertRaises(SystemExit):
            replay.score(built["key.json"], {}, [{"matches": judged(["nope"], None)}])
        with self.assertRaises(SystemExit):
            replay.score(built["key.json"], {}, [{"matches": judged([fid, fid], None)}])

    def run_cli(self, *args: str) -> subprocess.CompletedProcess:
        run = subprocess.run(
            [sys.executable, "-I", str(SCRIPT), *args], capture_output=True, text=True
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        return run

    def test_cli_builds_then_scores(self):
        self.run_cli(*self.build_args())
        key = json.loads((self.out / "key.json").read_text())
        fid = next(
            fid for fid, entry in key["findings"].items() if entry["arm"] == "ens"
        )
        (self.tmp / "labels.json").write_text(json.dumps({"7": ["R1"]}))
        (self.tmp / "judge.json").write_text(
            json.dumps({"matches": judged([fid], "R1")})
        )
        self.run_cli(
            "score",
            "--key",
            str(self.out / "key.json"),
            "--labels",
            str(self.tmp / "labels.json"),
            "--judge",
            str(self.tmp / "judge.json"),
            "--out",
            str(self.tmp / "score.json"),
        )
        report = json.loads((self.tmp / "score.json").read_text())
        self.assertEqual(report["judges"][0]["prs"]["7"]["ens"]["roots"], ["R1"])
        for command in ([], ["build"], ["score"]):
            self.assertIn("usage", self.run_cli(*command, "--help").stdout)


if __name__ == "__main__":
    unittest.main()
