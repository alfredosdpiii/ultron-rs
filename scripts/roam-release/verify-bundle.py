#!/usr/bin/env python3
"""Offline verifier for an unpacked Ultron Roam release bundle or installed prefix."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

EXPECTED_UPSTREAM_PIN = "d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb"
EXPECTED_QUICKJS_VERSION = "3.6.2"
EXPECTED_QUICKJS_SHA256 = "d4c9375f2b1ca4dc95f72c8aa2982a7a9951ac8011490d79c6582df732b4bbd9"
EXPECTED_PLUGINS = 44
EXPECTED_COMMANDS = 25
EXPECTED_FLAGS = 22
EXPECTED_SPECS = 58
VERIFIED_STATE = "verified"
REQUIRED_LICENSES = ("LICENSE", "NOTICE", "THIRD_PARTY_LICENSES.txt")
FORBIDDEN_LEAK_MARKERS = ("/home/", "ultron-worktrees", "CARGO_MANIFEST_DIR")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_file_entry(root: Path, entry: dict[str, Any], mode: str) -> str | None:
    rel = entry["path"] if mode == "bundle" else entry.get("install_path")
    if not rel:
        return None
    target = root / rel
    if not target.is_file():
        return f"missing artifact: {rel}"
    actual_size = target.stat().st_size
    if actual_size != entry["size"]:
        return f"size mismatch for {rel}: expected {entry['size']}, got {actual_size}"
    actual_sha = sha256_file(target)
    if actual_sha != entry["sha256"]:
        return f"sha256 mismatch for {rel}: expected {entry['sha256']}, got {actual_sha}"
    return None


def verify_manifest_metadata(manifest: dict[str, Any]) -> list[str]:
    qjs = manifest.get("quickjs_wasm", {})
    checks = [
        (manifest.get("schema_version") == 1, f"unexpected manifest schema_version: {manifest.get('schema_version')}"),
        (manifest.get("upstream_pin") == EXPECTED_UPSTREAM_PIN, "manifest upstream_pin mismatch"),
        (
            qjs.get("version") == EXPECTED_QUICKJS_VERSION and qjs.get("sha256") == EXPECTED_QUICKJS_SHA256,
            "manifest quickjs_wasm version or sha256 mismatch",
        ),
        (len(manifest.get("builtin_plugins", [])) == EXPECTED_PLUGINS, f"manifest expected {EXPECTED_PLUGINS} builtin_plugins"),
        (manifest.get("cli_commands_count") == EXPECTED_COMMANDS, f"manifest expected {EXPECTED_COMMANDS} cli_commands_count"),
        (manifest.get("cli_flags_count") == EXPECTED_FLAGS, f"manifest expected {EXPECTED_FLAGS} cli_flags_count"),
        (manifest.get("specs_count") == EXPECTED_SPECS, f"manifest expected {EXPECTED_SPECS} specs_count"),
        (bool(manifest.get("schemas")), "manifest schemas inventory is empty"),
        (bool(manifest.get("files")), "manifest files list is empty"),
    ]
    return [msg for ok, msg in checks if not ok]


def verify_ledger(ledger_path: Path) -> list[str]:
    if not ledger_path.is_file():
        return [f"missing parity ledger: {ledger_path}"]
    ledger = json.loads(ledger_path.read_text(encoding="utf-8"))
    plugins = ledger.get("plugins", [])
    commands = ledger.get("cli_commands", [])
    flags = ledger.get("cli_flags", [])
    specs = ledger.get("specs", [])
    followups = ledger.get("followup_milestones", [])
    checks = [
        (ledger.get("pin", {}).get("upstream_sha") == EXPECTED_UPSTREAM_PIN, "parity-ledger upstream_sha mismatch"),
        (len(plugins) == EXPECTED_PLUGINS, f"expected {EXPECTED_PLUGINS} plugins in parity-ledger, got {len(plugins)}"),
        (all(p.get("parity_status") == VERIFIED_STATE for p in plugins), "parity-ledger has unverified plugins"),
        (len(commands) == EXPECTED_COMMANDS, f"expected {EXPECTED_COMMANDS} cli_commands in parity-ledger, got {len(commands)}"),
        (all(c.get("parity_status") == VERIFIED_STATE for c in commands), "parity-ledger has unverified cli_commands"),
        (len(flags) == EXPECTED_FLAGS, f"expected {EXPECTED_FLAGS} cli_flags in parity-ledger, got {len(flags)}"),
        (len(specs) == EXPECTED_SPECS, f"expected {EXPECTED_SPECS} specs in parity-ledger, got {len(specs)}"),
        (ledger.get("summary", {}).get("open_phase1_blockers") == 0, "parity-ledger reports non-zero open_phase1_blockers"),
        (any(m.get("id") == "ERNDL-1059" for m in followups), "parity-ledger missing tracked Windows follow-up ERNDL-1059"),
    ]
    return [msg for ok, msg in checks if not ok]


def verify_leaks_and_assets(root: Path, manifest: dict[str, Any]) -> list[str]:
    errors = [
        f"missing or empty license file: share/ultron-roam/licenses/{lic}"
        for lic in REQUIRED_LICENSES
        if not (root / "share/ultron-roam/licenses" / lic).is_file()
        or (root / "share/ultron-roam/licenses" / lic).stat().st_size == 0
    ]
    errors.extend(
        f"missing schema artifact: share/ultron-roam/schemas/{schema}"
        for schema in manifest.get("schemas", [])
        if not (root / "share/ultron-roam/schemas" / schema).is_file()
    )
    docs_dir = root / "share/ultron-roam/docs"
    text_files = [
        root / "share/ultron-roam/release-manifest.json",
        root / "share/ultron-roam/parity-ledger.json",
        *(sorted(docs_dir.glob("*.md")) if docs_dir.is_dir() else []),
    ]
    for path in text_files:
        if not path.is_file():
            continue
        content = path.read_text(encoding="utf-8", errors="replace")
        rel = path.relative_to(root).as_posix()
        errors.extend(
            f"checkout path leak `{marker}` found in {rel}"
            for marker in FORBIDDEN_LEAK_MARKERS
            if marker in content
        )
    return errors


def verify_target(root: Path, mode: str) -> list[str]:
    manifest_path = root / "share/ultron-roam/release-manifest.json"
    if not manifest_path.is_file():
        return [f"missing release-manifest.json at {manifest_path}"]
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    errors = verify_manifest_metadata(manifest)
    file_errs = [err for entry in manifest.get("files", []) if (err := verify_file_entry(root, entry, mode))]
    errors.extend(file_errs)
    errors.extend(verify_leaks_and_assets(root, manifest))
    errors.extend(verify_ledger(root / "share/ultron-roam/parity-ledger.json"))
    return errors


def resolve_target(args: argparse.Namespace) -> tuple[Path, str]:
    if args.bundle:
        return args.bundle.resolve(), "bundle"
    if args.prefix:
        return args.prefix.resolve(), "prefix"
    root = (args.target or Path(__file__).resolve().parent).resolve()
    mode = "prefix" if (root / "bin/ultron-roam").is_file() else "bundle"
    return root, mode


def verify_bundle_cli() -> int:
    parser = argparse.ArgumentParser(description="Verify a Ultron Roam release bundle or installed prefix offline.")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--bundle", type=Path, help="Path to unpacked bundle directory")
    group.add_argument("--prefix", type=Path, help="Path to installed prefix directory")
    parser.add_argument("target", nargs="?", type=Path, help="Target directory (auto-detects bundle vs prefix)")
    root, mode = resolve_target(parser.parse_args())

    errors = verify_target(root, mode)
    if errors:
        for err in errors:
            print(f"FAIL: {err}", file=sys.stderr)
        return 1

    manifest = json.loads((root / "share/ultron-roam/release-manifest.json").read_text(encoding="utf-8"))
    print(
        f"OK ({mode}): version={manifest['version']} "
        f"files={len(manifest['files'])} "
        f"plugins={len(manifest['builtin_plugins'])} "
        f"specs={manifest['specs_count']} "
        f"schemas={len(manifest['schemas'])}"
    )
    return 0


raise SystemExit(verify_bundle_cli())
