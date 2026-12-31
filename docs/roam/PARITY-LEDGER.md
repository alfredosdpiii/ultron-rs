# Ultron Roam Phase 1 Differential Parity Ledger

- **Upstream Pin:** `earendil-works/pi` @ `d5c6ac060b2949b62a0ff274da7e27fb10ed0cbb`
- **Ultron Base:** `20cd82dd`
- **Phase 1 Status:** Verified for Linux and macOS (`0` open Phase 1 blockers)
- **Machine-Readable Ledgers:** `scripts/roam-parity/ledger.json` and `scripts/roam-release/parity-ledger.json`

## Coverage Summary

| Dimension | Verified | Total | Notes |
| --- | --- | --- | --- |
| Built-in Rust facets (`crates/roam-plugins/src/builtin/`) | 44 | 44 | Linked in-process, zero `unsafe`, declared co-located cycle `pi.chrome <-> pi.things` |
| CLI commands (`ultron roam` / `ultron-roam`) | 25 | 25 | All top-level, `config check`, and `plugin *` subcommands |
| CLI flags | 22 | 22 | 21 upstream flags + 1 Ultron headless extension (`--no-open`) |
| Formal TLA+ specs (`specs/roam*`) | 58 | 58 | Complete 58-PR DAG coverage via `./specs/check.sh` |
| JSON Schemas (`packages/roam-sdk/schema/`) | 5 | 5 | Bridge call, Chord v6, Ports envelope, v1 export & inventory schemas |
| Embedded `quickjs-wasi` WASM | 1 | 1 | Pinned `3.6.2` (`d4c9375f2b1ca4dc95f72c8aa2982a7a9951ac8011490d79c6582df732b4bbd9`) |

## Performance Budgets

| Metric | Budget | Enforcement |
| --- | --- | --- |
| Cold launch to signed-in interactive Home (p95) | <= 4000 ms | `apps/roam-web/test/live-release.mjs` (>= 5 cold starts) |
| 100 KiB HTML widget ready + hydrated (p95) | <= 750 ms | `apps/roam-web/test/live-widgets.mjs` |

## Follow-Up Milestones

- **`ERNDL-1059` (Windows support):** Explicitly tracked as a post-Linux/macOS follow-up milestone. Does not block Phase 1 Linux/macOS release sign-off.
