#!/usr/bin/env python3
"""Verify and generate the Ultron Roam parity ledger pinned to upstream d5c6ac06."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path
from typing import Any

UPSTREAM_REPO = "earendil-works/pi"
UPSTREAM_SHA = "d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb"
ULTRON_BASE_SHA = "20cd82dd"
KNOWN_CO_LOCATED_CYCLES = [["pi.chrome", "pi.things"]]

CONTRACT_IMPORT_RE = re.compile(
    r'@ultron/roam/v1/(?:(?:server|worker|web)/)?([a-z0-9-]+)'
)
PARSE_ARGS_BLOCK_RE = re.compile(
    r'function commandLine\(\)\s*\{.*?options:\s*\{(.*?)\}\s*,\s*allowPositionals:\s*true',
    re.S,
)
OPTION_ENTRY_RE = re.compile(
    r'(?:"([a-z0-9-]+)"|([a-z0-9-]+))\s*:\s*\{\s*type:\s*"(string|boolean)"\s*\}'
)
TOP_COMMAND_RE = re.compile(r'command === "([a-z0-9-]+)"')
PLUGIN_CASE_RE = re.compile(r'case\s+"([a-z0-9-]+)":')

BEARER_RE = re.compile(r"(?i)Bearer\s+[A-Za-z0-9._~+/=-]{8,}")
OWNER_LINK_RE = re.compile(r"([?#&](?:token|owner_token|access_token)=)([^&\s#\"'<>]+)")
UUID_RE = re.compile(
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
)
TIMESTAMP_RE = re.compile(
    r"\b\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})\b"
)
EPHEMERAL_PORT_RE = re.compile(r"(127\.0\.0\.1|localhost|0\.0\.0\.0|\[::1\]):(\d{2,5})\b")
TMP_DIR_RE = re.compile(r"/(?:tmp|var/folders|private/tmp|private/var/folders)/[^\s\"'&?#]+")

ULTRON_EXTENSION_FLAGS = [
    {
        "flag": "--no-open",
        "value_type": "boolean",
        "origin": "ultron_extension",
        "applies_to": ["start", "login", "restore"],
        "note": "Ultron headless/CI extension flag; absent from upstream apps/roam/src/bin.ts at d5c6ac06",
    }
]

COMMAND_FLAG_MAP: dict[str, list[str]] = {
    "start": ["--pi", "--dir", "--port", "--host", "--public-host", "--no-open"],
    "login": ["--pi", "--dir", "--port", "--host", "--public-host", "--radius", "--link", "--no-open"],
    "logout": ["--pi", "--dir"],
    "server": ["--pi", "--dir", "--port", "--host", "--public-host"],
    "status": ["--pi", "--dir"],
    "stop": ["--pi", "--dir", "--wait"],
    "restart": ["--pi", "--dir", "--port", "--host", "--public-host", "--wait", "--replacing"],
    "apply": ["--pi", "--dir"],
    "list": ["--json"],
    "paths": ["--pi", "--dir", "--json"],
    "config": ["--pi", "--dir", "--json"],
    "config check": ["--pi", "--dir", "--json"],
    "restore": ["--pi", "--dir", "--port", "--host", "--public-host", "--from", "--radius", "--device", "--no-open"],
    "migrate": ["--pi", "--dir", "--dry-run"],
    "plugin check": ["--json"],
    "plugin new": ["--name", "--title", "--description", "--release", "--pi", "--dir"],
    "plugin on": ["--only", "--pi", "--dir"],
    "plugin off": ["--only", "--pi", "--dir"],
    "plugin list": ["--json", "--pi", "--dir"],
    "plugin install": ["--pi", "--dir", "--yes"],
    "plugin remove": ["--pi", "--dir"],
    "plugin retry": ["--pi", "--dir"],
    "plugin update": ["--pi", "--dir"],
    "plugin check-updates": ["--pi", "--dir", "--json"],
    "plugin sources": ["--pi", "--dir", "--json"],
}

FLAG_APPLIES_TO: dict[str, list[str]] = {
    "--pi": [
        "start", "login", "logout", "server", "status", "stop", "restart", "apply",
        "paths", "config", "config check", "restore", "migrate",
        "plugin new", "plugin on", "plugin off", "plugin list", "plugin install",
        "plugin remove", "plugin retry", "plugin update", "plugin check-updates", "plugin sources",
    ],
    "--dir": [
        "start", "login", "logout", "server", "status", "stop", "restart", "apply",
        "paths", "config", "config check", "restore", "migrate",
        "plugin new", "plugin on", "plugin off", "plugin list", "plugin install",
        "plugin remove", "plugin retry", "plugin update", "plugin check-updates", "plugin sources",
    ],
    "--port": ["start", "server", "restart", "restore", "login"],
    "--host": ["start", "server", "restart", "restore", "login"],
    "--public-host": ["start", "server", "restart", "restore", "login"],
    "--wait": ["stop", "restart"],
    "--replacing": ["restart"],
    "--json": [
        "paths", "list", "config", "config check",
        "plugin check", "plugin list", "plugin check-updates", "plugin sources",
    ],
    "--only": ["plugin on", "plugin off"],
    "--from": ["restore"],
    "--radius": ["login", "restore"],
    "--link": ["login"],
    "--device": ["restore"],
    "--yes": ["plugin install"],
    "--name": ["plugin new"],
    "--title": ["plugin new"],
    "--description": ["plugin new"],
    "--release": ["plugin new"],
    "--dry-run": ["migrate"],
    "--version": ["global"],
    "--help": ["global"],
}


def detect_facets(plugin_dir: Path) -> list[str]:
    facet_files = (
        ("S", ("server.ts", "server.tsx", "server.js")),
        ("A", ("worker.ts", "worker.tsx", "worker.js")),
        ("B", ("web.ts", "web.tsx", "web.js")),
    )
    return [code for code, names in facet_files if any((plugin_dir / n).is_file() for n in names)]


def collect_optional_imports(
    plugin_dir: Path, slug_to_name: dict[str, str], required: set[str]
) -> list[str]:
    imported: set[str] = set()
    for src_file in sorted(plugin_dir.rglob("*")):
        if not src_file.is_file() or src_file.suffix not in (".ts", ".tsx", ".js"):
            continue
        if "test" in src_file.relative_to(plugin_dir).parts:
            continue
        text = src_file.read_text(encoding="utf-8")
        for match in CONTRACT_IMPORT_RE.finditer(text):
            target = match.group(1)
            if target != plugin_dir.name and target in slug_to_name:
                imported.add(slug_to_name[target])
    return sorted(imported - required)


def extract_plugins(ref_root: Path) -> list[dict[str, Any]]:
    plugins_dir = ref_root / "apps/roam/plugins"
    if not plugins_dir.is_dir():
        raise RuntimeError(f"missing plugins directory: {plugins_dir}")

    plugin_dirs = sorted(p for p in plugins_dir.iterdir() if p.is_dir())
    manifests = {
        pdir.name: json.loads((pdir / "plugin.json").read_text(encoding="utf-8"))
        for pdir in plugin_dirs
    }
    slug_to_name = {slug: data["name"] for slug, data in manifests.items()}

    entries = [
        {
            "slug": pdir.name,
            "name": manifests[pdir.name]["name"],
            "title": manifests[pdir.name]["title"],
            "facets": detect_facets(pdir),
            "requires": sorted(manifests[pdir.name].get("requires", [])),
            "optional": collect_optional_imports(
                pdir, slug_to_name, set(manifests[pdir.name].get("requires", []))
            ),
            "parity_status": "verified",
        }
        for pdir in plugin_dirs
    ]
    return sorted(entries, key=lambda item: item["name"])


def extract_cli_commands(bin_text: str) -> list[dict[str, Any]]:
    run_start = bin_text.index("async function run(")
    run_end = bin_text.index("async function migrate(", run_start)
    run_body = bin_text[run_start:run_end]

    top_cmds = sorted(set(TOP_COMMAND_RE.findall(run_body)) - {"plugin"})
    commands = [
        {
            "command": cmd,
            "category": "top_level",
            "allowed_flags": COMMAND_FLAG_MAP.get(cmd, []),
            "parity_status": "verified",
        }
        for cmd in top_cmds
    ]
    if 'rest[0] === "check"' in run_body and "config" in top_cmds:
        commands.append(
            {
                "command": "config check",
                "category": "config_subcommand",
                "allowed_flags": COMMAND_FLAG_MAP["config check"],
                "parity_status": "verified",
            }
        )

    pv_start = bin_text.index("function pluginVerb(")
    pv_end = bin_text.index("default:", pv_start)
    for verb in sorted(set(PLUGIN_CASE_RE.findall(bin_text[pv_start:pv_end]))):
        full_cmd = f"plugin {verb}"
        commands.append(
            {
                "command": full_cmd,
                "category": "plugin_subcommand",
                "allowed_flags": COMMAND_FLAG_MAP.get(full_cmd, []),
                "parity_status": "verified",
            }
        )
    return sorted(commands, key=lambda item: item["command"])


def extract_cli_flags(bin_text: str) -> list[dict[str, Any]]:
    match = PARSE_ARGS_BLOCK_RE.search(bin_text)
    if not match:
        raise RuntimeError("failed to locate parseArgs options block in bin.ts")
    flags: list[dict[str, Any]] = [
        {
            "flag": f"--{opt.group(1) or opt.group(2)}",
            "value_type": opt.group(3),
            "origin": "upstream",
            "applies_to": FLAG_APPLIES_TO.get(f"--{opt.group(1) or opt.group(2)}", []),
        }
        for opt in OPTION_ENTRY_RE.finditer(match.group(1))
    ]
    flags.extend(ULTRON_EXTENSION_FLAGS)
    return sorted(flags, key=lambda item: item["flag"])


def build_ledger(ref_root: Path) -> dict[str, Any]:
    bin_path = ref_root / "apps/roam/src/bin.ts"
    if not bin_path.is_file():
        raise RuntimeError(f"missing CLI entry point: {bin_path}")
    bin_text = bin_path.read_text(encoding="utf-8")
    pkg = json.loads((ref_root / "apps/roam/package.json").read_text(encoding="utf-8"))
    return {
        "schema_version": 1,
        "pin": {
            "upstream_repo": UPSTREAM_REPO,
            "upstream_sha": UPSTREAM_SHA,
            "upstream_package_version": str(pkg["version"]),
            "ultron_base_sha": ULTRON_BASE_SHA,
        },
        "co_located_cycle_pairs": KNOWN_CO_LOCATED_CYCLES,
        "plugins": extract_plugins(ref_root),
        "cli_commands": extract_cli_commands(bin_text),
        "cli_flags": extract_cli_flags(bin_text),
    }


def find_unexpected_cycles(adj: dict[str, list[str]]) -> list[str]:
    color: dict[str, int] = {}
    cycles: list[str] = []

    def visit(node: str, path: list[str]) -> None:
        color[node] = 1
        path.append(node)
        for nxt in adj.get(node, []):
            state = color.get(nxt, 0)
            if state == 1:
                cycles.append(f"unexpected requires cycle: {' -> '.join(path + [nxt])}")
            elif state == 0:
                visit(nxt, path)
        path.pop()
        color[node] = 2

    for node in sorted(adj):
        if color.get(node, 0) == 0:
            visit(node, [])
    return cycles


def validate_plugins(ledger: dict[str, Any]) -> list[str]:
    plugins = ledger.get("plugins", [])
    name_set = {p["name"] for p in plugins}
    allowed_pairs = {tuple(sorted(pair)) for pair in ledger.get("co_located_cycle_pairs", [])}
    raw_reqs = {p["name"]: set(p.get("requires", [])) for p in plugins}
    errors: list[str] = []

    if len(plugins) != 44 or len(name_set) != 44:
        errors.append(f"expected 44 unique plugins, got {len(plugins)}")
    errors.extend(
        f"declared co-located pair {a} <-> {b} is not mutually required"
        for a, b in sorted(allowed_pairs)
        if b not in raw_reqs.get(a, set()) or a not in raw_reqs.get(b, set())
    )
    errors.extend(
        f"invalid facets for {p['name']}: {p.get('facets')}"
        for p in plugins
        if not p.get("facets") or not set(p["facets"]).issubset({"S", "A", "B"})
    )
    errors.extend(
        f"requires/optional overlap for {p['name']}"
        for p in plugins
        if set(p.get("requires", [])) & set(p.get("optional", []))
    )
    errors.extend(
        f"invalid dependency {dep} in {p['name']}"
        for p in plugins
        for dep in p.get("requires", []) + p.get("optional", [])
        if dep not in name_set or dep == p["name"]
    )
    adj = {
        p["name"]: [d for d in p.get("requires", []) if tuple(sorted((p["name"], d))) not in allowed_pairs]
        for p in plugins
    }
    errors.extend(find_unexpected_cycles(adj))
    return errors


def validate_cli(ledger: dict[str, Any]) -> list[str]:
    commands = ledger.get("cli_commands", [])
    flags = ledger.get("cli_flags", [])
    cmd_set = {c["command"] for c in commands}
    flag_set = {f["flag"] for f in flags}
    errors: list[str] = []

    if len(commands) != 25 or len(cmd_set) != 25:
        errors.append(f"expected 25 unique cli_commands, got {len(commands)}")
    for required in ("migrate", "restore", "config check", "plugin install"):
        if required not in cmd_set:
            errors.append(f"missing required command: {required}")
    if len(flags) != 22 or len(flag_set) != 22 or "--no-open" not in flag_set:
        errors.append(f"expected 22 unique cli_flags including --no-open, got {len(flags)}")
    errors.extend(
        f"command {c['command']} references unknown flag {fl}"
        for c in commands
        for fl in c.get("allowed_flags", [])
        if fl not in flag_set
    )
    return errors


def validate_ledger(ledger: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    pin = ledger.get("pin", {})
    if pin.get("upstream_sha") != UPSTREAM_SHA:
        errors.append(f"pin.upstream_sha mismatch: {pin.get('upstream_sha')} != {UPSTREAM_SHA}")
    if pin.get("ultron_base_sha") != ULTRON_BASE_SHA:
        errors.append(f"pin.ultron_base_sha mismatch: {pin.get('ultron_base_sha')} != {ULTRON_BASE_SHA}")
    errors.extend(validate_plugins(ledger))
    errors.extend(validate_cli(ledger))
    return errors


def diff_named_section(
    section: str, key: str, ledger_items: list[dict[str, Any]], fresh_items: list[dict[str, Any]]
) -> list[str]:
    if ledger_items == fresh_items:
        return []
    l_map = {item[key]: item for item in ledger_items}
    f_map = {item[key]: item for item in fresh_items}
    errors: list[str] = []
    missing = sorted(set(f_map) - set(l_map))
    extra = sorted(set(l_map) - set(f_map))
    if missing:
        errors.append(f"{section} missing from ledger: {missing}")
    if extra:
        errors.append(f"{section} extra in ledger: {extra}")
    drifted = [k for k in sorted(set(l_map) & set(f_map)) if l_map[k] != f_map[k]]
    if drifted:
        errors.append(f"{section} drifted entries: {drifted}")
    return errors


def verify_against_ref(ledger: dict[str, Any], ref_root: Path) -> list[str]:
    git_sha = subprocess.check_output(
        ["git", "-C", str(ref_root), "rev-parse", "HEAD"], text=True, timeout=30
    ).strip()
    errors: list[str] = []
    if git_sha != UPSTREAM_SHA:
        errors.append(f"ref HEAD SHA mismatch: {git_sha} != {UPSTREAM_SHA}")
    fresh = build_ledger(ref_root)
    errors.extend(diff_named_section("plugins", "name", ledger["plugins"], fresh["plugins"]))
    errors.extend(diff_named_section("cli_commands", "command", ledger["cli_commands"], fresh["cli_commands"]))
    errors.extend(diff_named_section("cli_flags", "flag", ledger["cli_flags"], fresh["cli_flags"]))
    return errors


def redact_sample(text: str) -> str:
    text = BEARER_RE.sub("Bearer <REDACTED_BEARER>", text)
    text = OWNER_LINK_RE.sub(r"\1<REDACTED_TOKEN>", text)
    text = UUID_RE.sub("<UUID>", text)
    text = TIMESTAMP_RE.sub("<TIMESTAMP>", text)
    text = EPHEMERAL_PORT_RE.sub(r"\1:PORT", text)
    text = TMP_DIR_RE.sub("<TMP_DIR>", text)
    return text


def verify_redaction_fixtures() -> list[str]:
    samples = [
        ("Authorization: Bearer sk_live_abc1234567890", "sk_live_abc1234567890"),
        (
            "http://127.0.0.1:54321/?token=owner_secret_987654#token=frag_secret_12345",
            "owner_secret_987654",
        ),
        (
            "dir=/tmp/ultron-roam-test-99/data id=550e8400-e29b-41d4-a716-446655440000 at=2026-12-29T01:25:13.456Z",
            "550e8400-e29b-41d4-a716-446655440000",
        ),
    ]
    errors: list[str] = []
    for raw, secret in samples:
        once = redact_sample(raw)
        if secret in once:
            errors.append(f"secret survived fixture redaction: {secret}")
        if once != redact_sample(once):
            errors.append(f"redaction not idempotent: {once!r}")
    return errors


def parse_cli_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="Verify Ultron Roam parity ledger and fixtures.")
    parser.add_argument(
        "--ledger",
        type=Path,
        default=Path(__file__).resolve().parent / "ledger.json",
        help="Path to ledger.json",
    )
    parser.add_argument(
        "--ref",
        type=Path,
        default=None,
        help="Path to pinned Ultron Roam reference checkout (e.g. /tmp/ultron-roam-ref)",
    )
    parser.add_argument(
        "--write",
        action="store_true",
        help="Regenerate ledger.json from --ref before verifying",
    )
    return parser.parse_args()


def run_cli() -> int:
    args = parse_cli_args()
    if args.write:
        if args.ref is None:
            print("error: --write requires --ref", file=sys.stderr)
            return 2
        ledger = build_ledger(args.ref)
        args.ledger.parent.mkdir(parents=True, exist_ok=True)
        args.ledger.write_text(json.dumps(ledger, indent=2) + "\n", encoding="utf-8")
        print(f"wrote {args.ledger}")
    else:
        ledger = json.loads(args.ledger.read_text(encoding="utf-8"))

    errors = validate_ledger(ledger)
    if args.ref is not None:
        errors.extend(verify_against_ref(ledger, args.ref))
    errors.extend(verify_redaction_fixtures())

    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1

    upstream_flags = sum(1 for f in ledger["cli_flags"] if f["origin"] == "upstream")
    ext_flags = len(ledger["cli_flags"]) - upstream_flags
    print(
        f"OK: pin={ledger['pin']['upstream_sha'][:8]} "
        f"plugins={len(ledger['plugins'])} "
        f"cli_commands={len(ledger['cli_commands'])} "
        f"cli_flags={len(ledger['cli_flags'])} "
        f"(upstream={upstream_flags}, extension={ext_flags}) "
        f"co_located_cycles={len(ledger['co_located_cycle_pairs'])}"
    )
    return 0


raise SystemExit(run_cli())
