---
name: tear
description: "Property-based and stateful model-based testing with anomalyco/tear (@anomaly/tear, tear-pbt, tear-host, tpbt1_ replay tokens) in Rust and TypeScript, integrated with Ultron's external verify store (~/.ultron/verify/<repo-id>/generative/pbt/tear/)."
metadata:
  source: anomalyco/tear skill (https://github.com/anomalyco/tear)
---

# Tear Property-Based & Model-Based Testing

Tear runs deterministic, shrinkable property tests (`tear-pbt`, `@anomaly/tear/pbt`, `TearPBT`) and stateful model-based tests (`@anomaly/tear/mbt`, `tear-host`, `*.tear.ts`, `*.system.ts`) that replay any failure from a single `tpbt1_...` token.

## Choosing PBT vs MBT

- **Property test (PBT):** pure functions, parsers, encoders, data structures, single-call contracts (`parse(format(x)) == x`, interval merging, sorting invariants).
- **Model-based test (MBT):** stateful services, queues, leases, caches, check-then-act concurrency races, multi-process systems (`*.tear.ts`, `*.system.ts`, or Rust `tear-host`).

## External Verify Store Layout

Keep persistent Tear harnesses outside the target repo under `~/.ultron/verify/<repo-id>/`:

- `generative/pbt/tear/*.tear.ts` and `*.system.ts` — discovered and executed by `ultron verify pbt` via `tear test <target> --json` (with `TARGET_REPO_ROOT` and `PBT_FAILURE_DIR=<store>/cache/tear-failures` set).
- `generative/pbt/tear/<crate>/Cargo.toml` — if `tear-host` is a dependency, discovered and run via `tear test <dir> --json`; if `generative/pbt/tear/Cargo.toml` uses `tear-pbt` without `tear-host`, run via `cargo test` with `PBT_FAILURE_DIR=<store>/cache/tear-failures`.
- `generative/pbt/rs/Cargo.toml` — Rust `tear-pbt` / `proptest` suites run via `cargo test` with `PBT_FAILURE_DIR` redirected to `<store>/cache/tear-failures` so failure artifacts never dirty the target repo.
- `generative/pbt/ts/*.tear.ts` — also discovered by `ultron verify pbt`.

## TypeScript Quick Reference

Install: `npm i -D @anomaly/tear` (MBT also requires Bun on PATH; check with `tear doctor`).

- **PBT (`@anomaly/tear/pbt` + `/vitest`, `/bun`, `/jest`, `/node`):**
  - Use `property(gen1, ..., (a, ..., cx) => ...)` with `propTest(name, prop)`.
  - Keep generator ranges small (`0..10`, short arrays, a few distinct keys) so boundary collisions occur often; build valid inputs with `map` rather than heavy `filter`/`assume`.
  - Check the whole contract, not one symptom. Replay failures with `PBT_REPLAY=tpbt1_...` and pin fixed bugs with `.example([...])`.
- **MBT (`@anomaly/tear/mbt`):**
  - Wrap the system in `host({ open, act, observe, close })` (start with a local host; escalate to `js()` / `*.system.ts` only for cross-process bugs).
  - Export `test({ id, maxSteps, concurrency, hosts, state, choices, act, reply, check })`.
  - **Name every assertion** (`assert(cond, "name")`, `expect(x, "name")`): Tear groups and shrinks by assertion name.
  - Keep `choices` and `check` read-only and synchronous; keep `state` JSON-only for what the app cannot report; avoid wall clocks and `Math.random` in test code.

## Rust Quick Reference

- **PBT (`tear-pbt`):** use `#[tear_pbt::test]` under `cargo test`. Set `PBT_FAILURE_DIR` into `<store>/cache/tear-failures` (automatic under `ultron verify pbt`).
- **MBT (`tear-host`):** implement a `tear-host` crate under `<store>/generative/pbt/tear/<name>/` speaking Tear's host protocol (`open`, `act`, `observe`, `close`) so `tear test <dir> --json` drives and shrinks action sequences.
- Use Git dependencies from Tear's installation docs rather than machine-local `path =` checkouts.

## Pass-by-Pass Workflow

1. **Pass 1 (minimal loop):** one local host, 3 core actions, 1 reply check, 1 state invariant (`tear test <file> --runs 200`).
2. **Pass 2 (concurrency & edges):** enable `concurrency: 2` (or `3`) and offer racing actions twice in `choices` so check-then-act bugs surface in a single round (`[a | b]`). Add `--schedule random` or `pct` when using a host scheduler.
3. **Pass 3 (multi-process / system):** move to `*.system.ts` with `js()` / `tear-host` / fake external services only when the invariant spans process boundaries.

## Planted-Bug Proof (Mandatory Before Trusting a Green Suite)

Never trust a green harness until it catches a real fault:

1. Temporarily break one line of the code under test (or add `bug: "name"` in `test({...})` and run `tear test <file> --plant-bug`).
2. Confirm Tear exits `1`, shrinks the sequence, and prints a `tpbt1_...` replay token.
3. Replay with `--twice` (`tear test <file> --replay <token> --twice`) to confirm deterministic reproduction; if it diverges, remove wall-clock/randomness leakage from `observe` and replies.
4. Revert the planted bug (or run `--fixed`) and confirm exit `0`. Never leave a planted bug in production code.

## Uniform Exit Codes & Replay

| Exit code | Meaning | Ultron verify gate behavior |
|---|---|---|
| `0` | Pass | Recorded in `passed` |
| `1` | Counterexample found | Blocking; surfaces `tpbt1_...` token and exact replay command |
| `2` | Bounded / inconclusive | Blocking with diagnostic |
| `3` | Usage or infra error | Blocking with diagnostic |
| *(tool missing)* | Neither `tear` nor `npx` on PATH | Recorded in `not_checked` (never a false block) |

Replay a failure directly or through Ultron:

```sh
tear test <target> --replay tpbt1_... --twice
ultron verify pbt --replay tpbt1_... <target>
```
