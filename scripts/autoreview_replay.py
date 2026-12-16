#!/usr/bin/env python3
"""Offline, blinded replay of code-review findings, and score aggregation for the judge's answers.

  build  normalizes every arm's findings into one judge input, shuffled per PR, with a separate key
         that maps each opaque finding id back to its arm. Nothing is truncated: the manifest counts the
         nonempty fields before and after normalization and the build fails if they differ.
  score  decodes one or more judge outputs against the key and the confirmed reference roots.

No network and no model calls. Outputs can hold private review text: write them only under
.ultron/workstream/ensemble-v7/replay and never commit them.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import importlib
import json
import random
import re
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable, NoReturn

RLM_SRC = (
    Path(__file__).resolve().parents[1]
    / "packages"
    / "coding-agent"
    / "src"
    / "ultron"
    / "rlm"
)
DATASET_ARMS = ("xmpuspus", "old_ultron", "claude_fable")
FIELDS = ("claim", "why", "scenario", "evidence", "fix")
SOURCE_KEYS = {
    "claim": ("body", "summary", "claim"),
    "why": ("why",),
    "scenario": ("scenario", "failure_scenario"),
    "evidence": ("evidence",),
    "fix": ("suggestedFix",),
}
PAYLOAD_KEYS: dict[str, tuple[str, ...]] = {name: (name,) for name in FIELDS}
SEVERITY_TAG = re.compile(r"^\[([A-Za-z_ ]+)\]\s*(?=\S)")
FINDINGS, MATCHES = "findings", "matches"
METRICS = ("precision", "recall", "unique", "duplicates")


def fail(message: str) -> NoReturn:
    sys.exit(f"autoreview_replay: {message}")


def text_of(raw: dict[str, Any], keys: tuple[str, ...]) -> str:
    for key in keys:
        value = raw.get(key)
        if value is not None and not isinstance(value, str):
            fail(f"field {key!r} is {type(value).__name__}, expected text")
        if value and value.strip():
            return value
    return ""


def judge_finding(raw: dict[str, Any]) -> dict[str, str | None]:
    claim = text_of(raw, SOURCE_KEYS["claim"])
    if not claim:
        fail(f"finding without claim text: keys {sorted(raw)}")
    severity = raw.get("level") or raw.get("severity")
    tag = SEVERITY_TAG.match(claim) if "body" in raw else None
    if tag:
        severity, claim = tag.group(1).strip().lower(), claim[tag.end() :]
    return {
        "location": f"{raw['file']}:{raw['line']}" if raw.get("file") else "",
        "severity": severity,
        "claim": claim,
        **{name: text_of(raw, SOURCE_KEYS[name]) for name in FIELDS if name != "claim"},
    }


def field_counts(
    findings: list[dict[str, Any]], keys: dict[str, tuple[str, ...]]
) -> dict[str, int]:
    return {
        "findings": len(findings),
        **{
            name: sum(bool(text_of(item, keys[name])) for item in findings)
            for name in FIELDS
        },
    }


def last_object(text: str, member: str) -> dict[str, Any] | None:
    """Last JSON object naming `member` in an archive of log lines and JSON.

    Objects start at a line beginning with `{`, so pretty-printed and one-line reports both read whole.
    A malformed chunk naming `member` raises ValueError instead of falling back to an earlier object."""
    parsed = [parse_chunk(chunk, member) for chunk in re.split(r"(?m)^(?=\{)", text)]
    objects = [value for value in parsed if value is not None]
    return objects[-1] if objects else None


def parse_chunk(chunk: str, member: str) -> dict[str, Any] | None:
    try:
        value, _ = json.JSONDecoder().raw_decode(chunk)
    except ValueError as error:
        if chunk.startswith("{") and f'"{member}"' in chunk:
            raise ValueError(f"malformed {member!r} object: {error}") from error
        return None
    return (
        value
        if isinstance(value, dict) and isinstance(value.get(member), list)
        else None
    )


def archived_object(path: Path, member: str) -> dict[str, Any]:
    try:
        found = last_object(path.read_text(), member)
    except ValueError as error:
        fail(f"{path}: {error}")
    if found is None:
        fail(f"{path}: no object with a {member} list")
    return found


def curate(findings: list[dict[str, Any]]) -> list[dict[str, Any]]:
    sys.path.insert(0, str(RLM_SRC))
    ensemble = importlib.import_module("autoreview_ensemble")
    raw = ensemble.without_lint_noise(copy.deepcopy(findings))
    for item in raw:
        item.setdefault("reviewers", [item.get("source")])
    return ensemble.curate_ensemble_findings(raw)[0]


@dataclass
class Arm:
    kind: str
    sha256: str
    by_pr: dict[str, list[dict[str, Any]]]
    raw_counts: dict[str, int] | None = None


def load_ensemble(directory: Path, replay: bool) -> Arm:
    by_pr: dict[str, list[dict[str, Any]]] = {}
    raw_counts: dict[str, int] = {}
    digest = hashlib.sha256()
    for path in sorted(directory.glob("*.json")):
        data = path.read_bytes()
        digest.update(path.name.encode() + data)
        output = archived_object(path, FINDINGS)
        raw_counts[path.stem] = len(output[FINDINGS])
        by_pr[path.stem] = curate(output[FINDINGS]) if replay else output[FINDINGS]
    if not by_pr:
        fail(f"{directory}: no <pr>.json files")
    return Arm(
        "replay" if replay else "finished", digest.hexdigest(), by_pr, raw_counts
    )


def load_arms(
    args: argparse.Namespace, dataset: list[dict[str, Any]]
) -> dict[str, Arm]:
    digest = hashlib.sha256(Path(args.dataset).read_bytes()).hexdigest()
    arms = {
        arm: Arm("dataset", digest, {str(entry["pr"]): entry[arm] for entry in dataset})
        for arm in DATASET_ARMS
    }
    for spec in args.ensemble:
        name, _, directory = spec.partition("=")
        if not directory or name in arms:
            fail(f"--ensemble expects a new NAME=DIR, got {spec!r}")
        arms[name] = load_ensemble(Path(directory), args.replay)
    return arms


@dataclass(frozen=True)
class Origin:
    arm: str
    pr: str
    index: int


Records = dict[str, dict[str, list[dict[str, str | None]]]]


@dataclass(frozen=True)
class Blinded:
    id: str
    origin: Origin
    finding: dict[str, str | None]


def blinded_pool(records: Records, pr: str, seed: int) -> list[Blinded]:
    pool = [
        (Origin(name, pr, index), finding)
        for name, by_pr in records.items()
        for index, finding in enumerate(by_pr[pr])
    ]
    random.Random(f"{seed}:{pr}").shuffle(pool)
    return [
        Blinded(f"P{pr}-F{position:02d}", origin, finding)
        for position, (origin, finding) in enumerate(pool, 1)
    ]


def arm_manifest(
    name: str, arm: Arm, normalized: dict[str, list[dict[str, str | None]]]
) -> dict[str, Any]:
    source = {pr: field_counts(arm.by_pr[pr], SOURCE_KEYS) for pr in normalized}
    payload = {
        pr: field_counts(findings, PAYLOAD_KEYS) for pr, findings in normalized.items()
    }
    if payload != source:
        fail(f"arm {name}: payload counts {payload} differ from source {source}")
    raw = {} if arm.raw_counts is None else {"rawFindings": arm.raw_counts}
    return {
        "kind": arm.kind,
        "sha256": arm.sha256,
        "source": source,
        "payload": payload,
        **raw,
    }


def normalize(arms: dict[str, Arm], prs: list[str]) -> Records:
    return {
        name: {pr: [judge_finding(raw) for raw in arm.by_pr[pr]] for pr in prs}
        for name, arm in arms.items()
    }


def judge_prs(
    pools: dict[str, list[Blinded]], dataset: list[dict[str, Any]], references: Any
) -> list[dict[str, Any]]:
    titles = {str(entry["pr"]): entry.get("title") for entry in dataset}
    return [
        {
            "pr": int(pr),
            "title": titles.get(pr),
            FINDINGS: [{"id": item.id, **item.finding} for item in pool],
            "references": references.get(pr),
        }
        for pr, pool in pools.items()
    ]


def common_prs(arms: dict[str, Arm], wanted: list[str]) -> list[str]:
    prs = [pr for pr in wanted if all(pr in arm.by_pr for arm in arms.values())]
    if not prs:
        fail(f"no PR is present in every arm (requested {wanted})")
    return prs


def build(args: argparse.Namespace) -> None:
    dataset = json.loads(Path(args.dataset).read_text())
    arms = load_arms(args, dataset)
    wanted = args.pr or [str(entry["pr"]) for entry in dataset]
    prs = common_prs(arms, wanted)
    records = normalize(arms, prs)
    pools = {pr: blinded_pool(records, pr, args.seed) for pr in prs}
    references = (
        json.loads(Path(args.references).read_text()) if args.references else {}
    )
    skipped = [pr for pr in wanted if pr not in prs]
    origins = {i.id: asdict(i.origin) for pool in pools.values() for i in pool}
    files = {
        "judge_input.json": {"prs": judge_prs(pools, dataset, references)},
        "key.json": {
            "seed": args.seed,
            "prs": prs,
            "arms": list(arms),
            FINDINGS: origins,
        },
        "manifest.json": {
            "seed": args.seed,
            "prs": prs,
            "skippedPrs": skipped,
            "arms": {n: arm_manifest(n, arms[n], records[n]) for n in arms},
        },
    }
    write_json(Path(args.out), files)
    print(
        f"wrote {args.out}: {len(prs)} PRs, {len(origins)} findings, skipped {skipped}"
    )


def write_json(directory: Path, files: dict[str, Any]) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name, value in files.items():
        (directory / name).write_text(
            json.dumps(value, indent=2, ensure_ascii=False) + "\n"
        )


@dataclass
class Row:
    findings: int
    judged: int
    hits: int
    precision: float | None
    roots: list[str]
    recall: float | None
    unique: list[str] | None
    duplicates: int
    unjudged: int


def judged_references(
    key: dict[str, Any], judge: dict[str, Any]
) -> dict[str, str | None]:
    judged: dict[str, str | None] = {}
    for match in judge[MATCHES]:
        fid = match.get("id")
        if fid not in key[FINDINGS]:
            fail(f"judge output names unknown finding id {fid!r}")
        if fid in judged:
            fail(f"judge output judges {fid!r} more than once")
        judged[fid] = match.get("reference")
    return judged


def hit_references(
    ids: list[str], judged: dict[str, str | None], confirmed: set[str]
) -> list[str]:
    return [
        ref
        for ref in (judged.get(fid) for fid in ids)
        if ref is not None and ref in confirmed
    ]


def make_row(
    ids: list[str],
    judged: dict[str, str | None],
    confirmed: set[str],
    peer_roots: set[str] | None,
) -> Row:
    """`peer_roots` is None while any peer finding is unjudged, which leaves `unique` unknown."""
    hits = hit_references(ids, judged, confirmed)
    unjudged = sum(fid not in judged for fid in ids)
    known = bool(confirmed) and not unjudged
    roots = sorted(set(hits))
    return Row(
        findings=len(ids),
        judged=len(ids) - unjudged,
        hits=len(hits),
        precision=len(hits) / len(ids) if known and ids else None,
        roots=roots,
        recall=len(roots) / len(confirmed) if known else None,
        unique=None
        if peer_roots is None
        else [root for root in roots if root not in peer_roots],
        duplicates=len(hits) - len(roots),
        unjudged=unjudged,
    )


def peer_roots(
    roots: dict[str, set[str]], judged_arms: set[str], name: str
) -> set[str] | None:
    peers = [other for other in roots if other != name]
    if not judged_arms.issuperset(peers):
        return None
    return set().union(*(roots[peer] for peer in peers))


def pr_rows(
    arms: dict[str, list[str]], judged: dict[str, str | None], confirmed: set[str]
) -> dict[str, Row]:
    roots = {
        name: set(hit_references(ids, judged, confirmed)) for name, ids in arms.items()
    }
    complete = {name for name, ids in arms.items() if all(fid in judged for fid in ids)}
    return {
        name: make_row(ids, judged, confirmed, peer_roots(roots, complete, name))
        for name, ids in arms.items()
    }


def arm_rows(
    key: dict[str, Any], labels: dict[str, list[str]], judged: dict[str, str | None]
) -> dict[str, dict[str, Row]]:
    """Every built PR and arm gets a row, so an arm with no findings still scores zero recall."""
    members: dict[str, dict[str, list[str]]] = {
        pr: {arm: [] for arm in key["arms"]} for pr in key["prs"]
    }
    for fid, origin in key[FINDINGS].items():
        members[origin["pr"]][origin["arm"]].append(fid)
    return {
        pr: pr_rows(arms, judged, set(labels.get(pr, [])))
        for pr, arms in members.items()
    }


def stat(values: list[float | None]) -> dict[str, Any]:
    known = [value for value in values if value is not None]
    mean = sum(known) / len(known) if known else None
    return {
        "mean": mean,
        "min": min(known, default=None),
        "max": max(known, default=None),
        "judges": len(known),
    }


def macro(rows: list[Row], pick: Callable[[Row], float | None]) -> float | None:
    values = [value for value in map(pick, rows) if value is not None]
    return sum(values) / len(values) if values else None


def judge_summary(
    rows_by_pr: dict[str, dict[str, Row]], arm: str
) -> dict[str, float | None]:
    rows = [arms[arm] for arms in rows_by_pr.values() if arm in arms]
    labeled = [row for row in rows if row.recall is not None]
    unique = [len(row.unique) for row in labeled if row.unique is not None]
    return {
        "precision": macro(rows, lambda row: row.precision),
        "recall": macro(rows, lambda row: row.recall),
        "unique": float(sum(unique))
        if labeled and len(unique) == len(labeled)
        else None,
        "duplicates": float(sum(row.duplicates for row in labeled))
        if labeled
        else None,
    }


def score(
    key: dict[str, Any], labels: dict[str, list[str]], judges: list[dict[str, Any]]
) -> dict[str, Any]:
    per_judge = [
        arm_rows(key, labels, judged_references(key, judge)) for judge in judges
    ]
    arms = sorted({origin["arm"] for origin in key[FINDINGS].values()})
    summaries = [{arm: judge_summary(rows, arm) for arm in arms} for rows in per_judge]
    judges_report = [
        {
            "prs": {
                pr: {arm: asdict(row) for arm, row in by_arm.items()}
                for pr, by_arm in rows.items()
            },
            "summary": summary,
        }
        for rows, summary in zip(per_judge, summaries)
    ]
    return {
        "judges": judges_report,
        "aggregate": {arm: aggregate(summaries, arm) for arm in arms},
    }


def aggregate(
    summaries: list[dict[str, dict[str, float | None]]], arm: str
) -> dict[str, dict[str, Any]]:
    return {
        metric: stat([summary[arm][metric] for summary in summaries])
        for metric in METRICS
    }


def score_command(args: argparse.Namespace) -> None:
    key = json.loads(Path(args.key).read_text())
    labels = json.loads(Path(args.labels).read_text()) if args.labels else {}
    judges = []
    for path in args.judge:
        judges.append(archived_object(Path(path), MATCHES))
    report = json.dumps(score(key, labels, judges), indent=2) + "\n"
    if args.out:
        Path(args.out).write_text(report)
        return
    sys.stdout.write(report)


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    sub = top.add_subparsers(dest="command", required=True)
    make = sub.add_parser(
        "build", help="write judge_input.json, key.json and manifest.json"
    )
    make.add_argument(
        "--dataset",
        required=True,
        help="dataset.json with xmpuspus, old_ultron and claude_fable arms per PR",
    )
    make.add_argument(
        "--ensemble",
        action="append",
        default=[],
        metavar="NAME=DIR",
        help="arm of <pr>.json outputs (last findings object wins); repeatable",
    )
    make.add_argument(
        "--replay",
        action="store_true",
        help="the --ensemble findings are raw archived ones: run the pipeline's curation on them. "
        "Finished outputs are never re-curated, so leave it off for those",
    )
    make.add_argument(
        "--pr",
        action="append",
        help="restrict to this PR number; default every PR present in every arm",
    )
    make.add_argument(
        "--references",
        help="JSON {pr: [reference text]} of confirmed references, copied into the judge input",
    )
    make.add_argument(
        "--seed",
        type=int,
        default=0,
        help="shuffle seed; the order is a pure function of seed and PR",
    )
    make.add_argument("--out", required=True, help="output directory")
    make.set_defaults(run=build)
    rate = sub.add_parser(
        "score",
        help="aggregate decoded judge outputs against confirmed reference roots",
    )
    rate.add_argument("--key", required=True, help="key.json from build")
    rate.add_argument(
        "--labels",
        help="JSON {pr: [confirmed reference ids]}; without it recall and precision stay null",
    )
    rate.add_argument(
        "--judge",
        action="append",
        required=True,
        help='judge output holding {"matches": [{"id", "reference"}]}; repeatable, one per judge run',
    )
    rate.add_argument("--out", help="write the report here instead of stdout")
    rate.set_defaults(run=score_command)
    return top


def main(argv: list[str] | None = None) -> None:
    args = parser().parse_args(argv)
    args.run(args)


if __name__ == "__main__":
    main()
